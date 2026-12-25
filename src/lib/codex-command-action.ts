/**
 * What a Codex command's result looks like in a history rollout: codex's
 * `{ formatted_output, exit_code }` envelope rather than bare output.
 */

export interface CodexCommandEnvelope {
  output: string
  exitCode: number
}

/**
 * Unwrap codex-acp's command-execution result envelope
 * (`createCommandExecutionCompleteUpdate`), which always sends BOTH
 * `formatted_output` and `exit_code`. Requiring both keys keeps a genuine
 * JSON payload (`{ output: … }`, `{ stdout: … }`, a lone `{ exit_code: 0 }`, …)
 * from being mistaken for the envelope. Returns null for anything else.
 */
export function parseCodexCommandEnvelope(
  raw: string
): CodexCommandEnvelope | null {
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch {
    return null
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return null
  }
  const obj = parsed as Record<string, unknown>
  if (
    typeof obj.exit_code !== "number" ||
    typeof obj.formatted_output !== "string"
  ) {
    return null
  }
  return { output: obj.formatted_output, exitCode: obj.exit_code }
}

/**
 * True for the one command envelope that means "the search ran fine and matched
 * nothing": codex derives an ACP tool status from the process exit code, and
 * rg/grep exit 1 when no line was selected, so a healthy negative search arrives
 * as a FAILED tool call carrying `{exit_code: 1, formatted_output: ""}`.
 *
 * Callers MUST first establish that the tool is a grep-like search
 * (`normalizeToolName(...) === "grep"`): exit 1 only means "nothing selected"
 * for grep-likes — for the list-files commands that classify as `glob`
 * (ls/find/…) it is a genuine failure, and a successful empty listing already
 * arrives with exit 0. The tool-name gate lives at the call sites because
 * `tool-call-normalization` imports this module, not the other way round.
 *
 * Whitespace-only output counts as empty, matching `<SearchResultsOutput>`,
 * which renders any blank body as "No matches" — a shell that echoes a bare
 * newline must not flip the same result between the neutral and the error
 * rendering. A real failure (exit ≥ 2, or any diagnostic text) is untouched.
 */
export function isCodexGrepNoMatchEnvelope(raw: string): boolean {
  const envelope = parseCodexCommandEnvelope(raw)
  return envelope?.exitCode === 1 && envelope.output.trim().length === 0
}
