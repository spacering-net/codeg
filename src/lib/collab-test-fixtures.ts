import type { CollabAgent, CollabTree } from "@/lib/collab"

/** An agent at work under conversation 1, for tests. */
export function collabAgentFixture(
  overrides: Partial<CollabAgent> = {}
): CollabAgent {
  return {
    conversation_id: 7,
    parent_id: 1,
    name: "tests",
    agent_type: "codex",
    bot_uid: null,
    title: null,
    task: "Fix the failing tests",
    options: null,
    status: "running",
    since: "2026-12-31T08:00:00Z",
    deleted: false,
    run_id: "run-7",
    connection_id: "conn-7",
    ...overrides,
  }
}

/** The tree of conversation 1 with `agents` in it, for tests. */
export function collabTreeFixture(
  agents: CollabAgent[] = [],
  overrides: Partial<CollabTree> = {}
): CollabTree {
  return {
    root_id: 1,
    root_paused: false,
    agents,
    runs: [],
    messages: [],
    ...overrides,
  }
}
