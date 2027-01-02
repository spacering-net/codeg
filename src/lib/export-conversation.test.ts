import { beforeEach, describe, expect, it, vi } from "vitest"

// Hoisted mocks must be declared before importing the module under test —
// these mocks gate the desktop-vs-web dispatch behaviour we're locking down.
vi.mock("@/lib/platform", () => ({
  isDesktop: vi.fn(),
}))
vi.mock("@tauri-apps/plugin-dialog", () => ({
  save: vi.fn(),
}))
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}))

import {
  exportAsHtml,
  exportAsMarkdown,
  type ExportConversationData,
  type ExportLabels,
} from "./export-conversation"
import { isDesktop } from "@/lib/platform"
import { save } from "@tauri-apps/plugin-dialog"
import { invoke } from "@tauri-apps/api/core"

const mockIsDesktop = vi.mocked(isDesktop)
const mockSave = vi.mocked(save)
const mockInvoke = vi.mocked(invoke)

// jsdom doesn't ship `URL.createObjectURL` / `revokeObjectURL`. Both are
// only reachable from the web-mode Blob path; stubbing them lets that
// branch execute end-to-end so the test can assert it ran without
// hitting the desktop Tauri plugins.
if (typeof URL.createObjectURL !== "function") {
  Object.defineProperty(URL, "createObjectURL", {
    configurable: true,
    value: () => "blob:mock",
  })
}
if (typeof URL.revokeObjectURL !== "function") {
  Object.defineProperty(URL, "revokeObjectURL", {
    configurable: true,
    value: () => {},
  })
}

// jsdom logs an unimplemented-navigation warning when `<a>.click()` fires
// on a real URL. The web Blob path triggers exactly that — neutralize the
// click so it doesn't pollute CI logs while still letting the rest of the
// flow run.
Object.defineProperty(HTMLAnchorElement.prototype, "click", {
  configurable: true,
  value: () => {},
})

function makeLabels(): ExportLabels {
  return {
    untitledConversation: "Untitled",
    agent: "Agent",
    model: "Model",
    status: "Status",
    started: "Started",
    updated: "Updated",
    tokens: "Tokens",
    duration: "Duration",
    inputTokens: "Input",
    outputTokens: "Output",
    cacheRead: "Cache read",
    cacheWrite: "Cache write",
    user: "User",
    assistant: "Assistant",
    system: "System",
    toolResult: "Tool result",
    toolError: "Tool error",
    turnFailed: "Turn failed",
    statusLabels: {},
  }
}

function makeData(): ExportConversationData {
  return {
    summary: {
      id: 1,
      folder_id: 1,
      title: "Test Conversation",
      title_locked: false,
      agent_type: "claude_code",
      status: "completed",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: null,
      message_count: 1,
      child_count: 0,
      created_at: "2026-05-27T00:00:00Z",
      updated_at: "2026-05-27T00:00:00Z",
      pinned_at: null,
    },
    turns: [
      {
        id: "t1",
        role: "user",
        blocks: [{ type: "text", text: "hello" }],
        timestamp: "2026-05-27T00:00:00Z",
      },
    ],
    sessionStats: null,
    labels: makeLabels(),
  }
}

/** What `run` writes of `data`. */
async function exported(
  run: (data: ExportConversationData) => Promise<unknown>,
  data: ExportConversationData
): Promise<string> {
  mockIsDesktop.mockReturnValue(true)
  mockSave.mockResolvedValue("/Users/me/out")
  mockInvoke.mockResolvedValue(undefined)
  await run(data)
  return (mockInvoke.mock.calls[0][1] as { contents: string }).contents
}

beforeEach(() => {
  vi.clearAllMocks()
})

// ---------------------------------------------------------------------------
// exportAsMarkdown — the function that triggered issue #202.
//
// The bug was: macOS WKWebView denied the legacy `<a download>` write at the
// TCC layer, but the front-end couldn't observe the failure and reported
// success. These tests lock the new contract:
//
//   - desktop happy path     → opens save dialog, invokes save_text_file,
//                              returns "saved"
//   - desktop cancellation   → returns "cancelled", does NOT invoke
//   - desktop write failure  → propagates as an exception (caller renders
//                              an error toast instead of a false success)
//   - web fallback           → uses the legacy Blob path, returns "saved",
//                              never imports the Tauri plugins
//
// If a future edit reverts to the bug pattern (synchronous Blob link from
// a desktop code path), one of these expectations will fail loudly.
// ---------------------------------------------------------------------------

describe("exportAsMarkdown", () => {
  describe("desktop mode", () => {
    beforeEach(() => {
      mockIsDesktop.mockReturnValue(true)
    })

    it("opens a save dialog with the Markdown filter and writes via save_text_file", async () => {
      mockSave.mockResolvedValue("/Users/me/out.md")
      mockInvoke.mockResolvedValue(undefined)

      const result = await exportAsMarkdown(makeData())

      expect(result).toBe("saved")
      expect(mockSave).toHaveBeenCalledTimes(1)
      const saveArgs = mockSave.mock.calls[0][0]!
      expect(saveArgs.filters).toEqual([
        { name: "Markdown", extensions: ["md"] },
      ])
      expect(saveArgs.defaultPath).toMatch(/\.md$/)

      expect(mockInvoke).toHaveBeenCalledTimes(1)
      const [command, payload] = mockInvoke.mock.calls[0]
      expect(command).toBe("save_text_file")
      expect(payload).toMatchObject({ path: "/Users/me/out.md" })
      expect(typeof (payload as { contents: string }).contents).toBe("string")
      expect((payload as { contents: string }).contents.length).toBeGreaterThan(
        0
      )
    })

    it("returns 'cancelled' and skips invoke when the user dismisses the dialog", async () => {
      mockSave.mockResolvedValue(null)

      const result = await exportAsMarkdown(makeData())

      expect(result).toBe("cancelled")
      expect(mockInvoke).not.toHaveBeenCalled()
    })

    it("propagates the error when the underlying write fails (no false success)", async () => {
      mockSave.mockResolvedValue("/Users/me/out.md")
      mockInvoke.mockRejectedValue(new Error("PermissionDenied"))

      await expect(exportAsMarkdown(makeData())).rejects.toThrow(
        "PermissionDenied"
      )
    })
  })

  describe("web mode", () => {
    beforeEach(() => {
      mockIsDesktop.mockReturnValue(false)
    })

    it("uses the Blob download path and never touches Tauri plugins", async () => {
      const result = await exportAsMarkdown(makeData())

      expect(result).toBe("saved")
      expect(mockSave).not.toHaveBeenCalled()
      expect(mockInvoke).not.toHaveBeenCalled()
    })
  })
})

// ---------------------------------------------------------------------------
// exportAsHtml — same dispatch contract as markdown; lock the HTML-specific
// filter so editors can't accidentally swap the suggested extension.
// ---------------------------------------------------------------------------

describe("exportAsHtml", () => {
  it("uses the HTML filter and routes through save_text_file on desktop", async () => {
    mockIsDesktop.mockReturnValue(true)
    mockSave.mockResolvedValue("/Users/me/out.html")
    mockInvoke.mockResolvedValue(undefined)

    const result = await exportAsHtml(makeData())

    expect(result).toBe("saved")
    expect(mockSave.mock.calls[0][0]!.filters).toEqual([
      { name: "HTML", extensions: ["html"] },
    ])
    expect(mockInvoke.mock.calls[0][0]).toBe("save_text_file")
  })
})

describe("a conversation of several agents", () => {
  const usage = (input: number, output: number) => ({
    input_tokens: input,
    output_tokens: output,
    cache_creation_input_tokens: 0,
    cache_read_input_tokens: 0,
  })

  /** A question to Claude Code, then one to Codex. */
  function dataOfTwo(): ExportConversationData {
    const data = makeData()
    data.summary.agent_type = "codex"
    data.summary.model = "gpt-5"
    data.turns = ["user", "assistant", "user", "assistant"].map((role, i) => ({
      id: `t${i}`,
      role: role as "user" | "assistant",
      blocks: [{ type: "text", text: `text ${i}` }],
      timestamp: "2026-05-27T00:00:00Z",
    }))
    data.turnAgents = ["claude_code", "claude_code", "codex", "codex"]
    data.sessionStats = { total_usage: usage(30, 7), total_duration_ms: 0 }
    data.agentStats = [
      {
        agent_type: "claude_code",
        stats: { total_usage: usage(10, 3), total_duration_ms: 0 },
      },
      {
        agent_type: "codex",
        stats: { total_usage: usage(20, 4), total_duration_ms: 0 },
      },
    ]
    return data
  }

  it("names each reply's agent in Markdown, and what each used", async () => {
    const contents = await exported(exportAsMarkdown, dataOfTwo())
    expect(contents.match(/^## .*$/gm)).toEqual([
      "## User",
      "## Claude Code",
      "## User",
      "## Codex",
    ])
    expect(contents.match(/^\| \*\*.*$/gm)).toEqual([
      "| **Agent** | Claude Code, Codex |",
      "| **Status** | completed |",
      expect.stringContaining("**Started**"),
      expect.stringContaining("**Updated**"),
      "| **Tokens** | Input: 30 · Output: 7 |",
      "| **Claude Code** | Input: 10 · Output: 3 |",
      "| **Codex** | Input: 20 · Output: 4 |",
    ])
  })

  it("names them in HTML, too", async () => {
    const contents = await exported(exportAsHtml, dataOfTwo())
    const speakers = contents.match(/<div class="role">.*?<\/div>/g)
    expect(speakers).toEqual(
      ["User", "Claude Code", "User", "Codex"].map(
        (who) => `<div class="role">${who}</div>`
      )
    )
    expect(contents).toContain("<td>Agent</td><td>Claude Code, Codex</td>")
    expect(contents).toContain("<td>Codex</td><td>Input: 20 · Output: 4</td>")
  })

  it("names only the one that said something, not the one it is on", async () => {
    const data = dataOfTwo()
    data.turnAgents = data.turns.map(() => "claude_code")
    delete data.agentStats
    const contents = await exported(exportAsMarkdown, data)
    expect(contents).toContain("| **Agent** | Claude Code |")
    expect(contents).not.toContain("Codex")
    expect(contents).not.toContain("gpt-5")
  })

  it("names one that only used something", async () => {
    const data = dataOfTwo()
    data.turnAgents = data.turns.map(() => "claude_code")
    const contents = await exported(exportAsMarkdown, data)
    expect(contents).toContain("| **Agent** | Claude Code, Codex |")
    expect(contents).toContain("| **Codex** | Input: 20 · Output: 4 |")
  })

  it("speaks of the assistant while there is only one", async () => {
    const data = dataOfTwo()
    delete data.turnAgents
    delete data.agentStats
    const contents = await exported(exportAsMarkdown, data)
    expect(contents.match(/^## .*$/gm)).toEqual([
      "## User",
      "## Assistant",
      "## User",
      "## Assistant",
    ])
    expect(contents).toContain("| **Agent** | Codex |")
    expect(contents).toContain("| **Model** | gpt-5 |")
    expect(contents).toContain("| **Tokens** | Input: 30 | Output: 7 |")
  })

  it("keeps what each turn used as it always was", async () => {
    const data = dataOfTwo()
    data.turns[1].usage = usage(10, 3)
    for (const run of [exportAsMarkdown, exportAsHtml]) {
      mockInvoke.mockClear()
      expect(await exported(run, data)).toContain("Input: 10 | Output: 3")
    }
  })
})

// A failed turn's line exports under its own label, never as text someone
// said — and its message is escaped like any other agent text.
describe("a failed turn", () => {
  function dataWithFailure(): ExportConversationData {
    const data = makeData()
    data.turns.push({
      id: "t2",
      role: "system",
      blocks: [{ type: "turn_error", message: "API Error: 503\n<overloaded>" }],
      timestamp: "2026-05-27T00:00:01Z",
    })
    return data
  }

  it("exports to Markdown as a labeled quote", async () => {
    const contents = await exported(exportAsMarkdown, dataWithFailure())
    expect(contents).toContain(
      "> **Turn failed**\n>\n> API Error: 503\n> <overloaded>"
    )
  })

  it.each([
    ["Markdown", exportAsMarkdown, "| **Status** | Failed |"],
    ["HTML", exportAsHtml, "<td>Status</td><td>Failed</td>"],
  ])("is the status %s names if it was the last", async (_to, run, line) => {
    const data = dataWithFailure()
    data.summary.status = "cancelled"
    data.summary.turn_failed = true
    data.labels.statusLabels = { cancelled: "Cancelled", failed: "Failed" }
    expect(await exported(run, data)).toContain(line)
  })

  it("exports to HTML as a labeled, escaped line", async () => {
    const contents = await exported(exportAsHtml, dataWithFailure())
    expect(contents).toContain(
      '<div class="turn-error"><strong>Turn failed</strong><br>API Error: 503<br>&lt;overloaded&gt;</div>'
    )
  })
})

// Note on exportAsImage: deliberately not unit-tested here.
//
// The image flow needs an iframe-rendered DOM (`iframe.onload` via
// `srcdoc`, body `scrollHeight`, `requestAnimationFrame`) and a canvas
// for `html-to-image` to rasterize — none of which jsdom supports. After
// `toPng` returns, the function is a thin wrapper that strips the
// `data:image/png;base64,` prefix and delegates to `downloadImage`, which
// owns the same desktop/web dispatch contract locked down above and is
// already shipped in production. Re-asserting that contract here would
// require mocking the entire iframe pipeline for marginal additional
// regression coverage.
