//! How a call of `delegate_to_agent` looks in the history of a conversation
//! from before agents had names (`collab_session`): the wrapper keys hosts nest
//! tool arguments under, the title/argument shape check
//! (`is_delegation_invocation`), and the structural scanner for opencode's
//! code-mode `execute` scripts. Pure functions over strings and JSON.

/// Wrapper keys hosts use to nest the real tool arguments. JSON-RPC servers
/// and MCP relays pack the call as `{name, arguments}` or `{params: {...}}`;
/// some agents stash the args under a generic `input`/`payload` next to
/// `_meta`; Cursor's MCP tool calls surface as
/// `{providerIdentifier, toolName, args: {...}}`. Mirrors the frontend
/// `ARGS_WRAPPER_KEYS` in `delegation-card.ts` so the two sides peel exactly
/// the same shapes.
pub const ARGS_WRAPPER_KEYS: [&str; 6] =
    ["arguments", "input", "params", "payload", "_meta", "args"];

/// Walk wrapper layers — and one level of double-encoded JSON-of-JSON — down to
/// the object that actually carries the `delegate_to_agent` arguments, and
/// return a clone of it. A node qualifies the moment it exposes any of
/// `task`/`agent_type`/`working_dir` as a string; otherwise we descend into the
/// known wrapper keys (depth-capped so pathological nesting can't loop).
///
/// Direct port of the frontend `findDelegationArgs` (`delegation-card.ts`): same
/// wrapper keys, same depth-4 cap, same "first object with a delegation field
/// wins" rule.
fn find_delegation_args(
    value: &serde_json::Value,
    depth: u8,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    if depth > 4 {
        return None;
    }
    // Double-encoded: some hosts ship `raw_input` as a JSON string whose
    // contents are themselves the arg blob. Parse one inner layer and recurse.
    if let Some(s) = value.as_str() {
        let inner: serde_json::Value = serde_json::from_str(s).ok()?;
        return find_delegation_args(&inner, depth + 1);
    }
    let obj = value.as_object()?;
    // Direct hit: this object declares a delegation field at its top level.
    // `assistant_id` counts whether a host sent it as a number or a string.
    if obj.get("task").and_then(|v| v.as_str()).is_some()
        || obj.get("agent_type").and_then(|v| v.as_str()).is_some()
        || obj.get("bot").and_then(|v| v.as_str()).is_some()
        || obj.get("working_dir").and_then(|v| v.as_str()).is_some()
        || obj
            .get("assistant_id")
            .is_some_and(|v| v.is_number() || v.is_string())
    {
        return Some(obj.clone());
    }
    // Otherwise peel a known wrapper layer.
    for key in ARGS_WRAPPER_KEYS {
        if let Some(child) = obj.get(key) {
            if let Some(found) = find_delegation_args(child, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

/// True when the ACP `tool_call` smells like an invocation of the
/// `delegate_to_agent` MCP tool. Defensive on both inputs because the host
/// agent gets to decide both fields:
///
/// * `title` is a free-form human-readable string the host composes. Some
///   hosts copy the MCP method verbatim (`mcp__codeg-mcp__delegate_to_agent`),
///   some prefix it with a verb (`Run mcp__…__delegate_to_agent`), some
///   rephrase it (`Delegate to codex`). We match by substring so any
///   form containing `delegate_to_agent` is captured.
/// * `raw_input` is the JSON arg blob the agent sent to the MCP server. The
///   `delegate_to_agent` schema requires `task` plus a target — `agent_type`,
///   or `assistant_id` for an assistant; `task` with either — after peeling
///   any wrapper layers via [`find_delegation_args`] — is a near-zero
///   false-positive shape check that catches any host that mangles the title
///   beyond recognition, including ones that wrap their tool-call args.
/// * on opencode's code-mode tool (title `execute`), `raw_input` is
///   `{"code": "<JS>"}` and the call lives in the script — see
///   [`code_mode_delegation_code`].
///
/// `commands::conversation_ops::inject_delegation_meta` goes by it: a block it
/// recognizes is given the state its child conversation is in.
pub fn is_delegation_invocation(title: &str, raw_input: Option<&str>) -> bool {
    let normalized_title = title.to_ascii_lowercase().replace([' ', '-'], "_");
    if normalized_title.contains("delegate_to_agent") {
        return true;
    }
    if let Some(raw) = raw_input {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
            if let Some(args) = find_delegation_args(&v, 0) {
                let has_task = args.get("task").and_then(|t| t.as_str()).is_some();
                let has_agent_type = args.get("agent_type").and_then(|a| a.as_str()).is_some();
                let has_assistant_id = args
                    .get("assistant_id")
                    .is_some_and(|v| v.is_number() || v.is_string());
                // One of the owner's assistants, by uid.
                let has_bot = args.get("bot").and_then(|b| b.as_str()).is_some();
                if has_task && (has_agent_type || has_assistant_id || has_bot) {
                    return true;
                }
            }
        }
    }
    // opencode's code-mode `execute` tool: the call lives in a JS `code`
    // string. Gated on that tool, whose every input-carrying frame (2.0.28
    // through 2.1.4) and history block are named `execute`: another tool's
    // `code` argument — a Playwright `browser_run_code` script that mocks the
    // call, say — is none.
    if title.trim().eq_ignore_ascii_case(CODE_MODE_TOOL_TITLE) {
        if let Some(raw) = raw_input {
            if code_mode_delegation_code(raw) {
                return true;
            }
        }
    }
    false
}

/// The title (live) and tool name (history) of opencode's code-mode tool.
const CODE_MODE_TOOL_TITLE: &str = "execute";

/// ── opencode 2.x "code-mode" delegation recognition ────────────────────────
///
/// opencode ≥2.x routes every MCP tool call through its built-in `execute`
/// tool: the model writes JavaScript
/// `await tools["codeg-mcp"].delegate_to_agent({ agent_type: "codex", task: `…` })`
/// and the call is `{title: "execute", raw_input: {"code": "<js>"}}`. Neither
/// earlier branch of [`is_delegation_invocation`] matches that: the title carries
/// no `delegate_to_agent`, and the args live inside a JS string invisible to
/// [`find_delegation_args`].
///
/// The recognizers below parse the `code` string with a small structural JS
/// scanner rather than regexes, and are STRICT about what counts as a call:
/// `tools` must be a standalone identifier reaching `delegate_to_agent(`
/// through a real accessor (`tools["codeg-mcp"].…` or `tools.<ns>.…`), and
/// the scan skips strings, template literals, and comments, so a task text
/// *quoting* such a call (or a comment mentioning one) is none.
///
/// Whether real (non-string, non-comment) JS in `code` calls
/// `delegate_to_agent(` through a `tools` accessor. No when the code exceeds
/// the scan cap, is structurally unbalanced before the call, or holds a `/`
/// that is neither a comment nor inside a string BEFORE the call: a regex
/// literal is indistinguishable from division to this scanner, and its body can
/// carry the quote, backtick or `//` that desynchronizes everything after it
/// (`/'/` opens a "string" that skips the real call and closes in a later
/// comment, which then reads as code).
fn code_mode_delegates(code: &str) -> bool {
    // A heuristic scan cap in UTF-8 bytes — the TS mirror measures the same.
    const MAX_CODE_BYTES: usize = 1 << 20;
    if code.len() > MAX_CODE_BYTES {
        return false;
    }
    let b = code.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        let skipped = match b[i] {
            b'`' => skip_js_template(code, i),
            b'\'' | b'"' => skip_js_string(code, i),
            b'/' if matches!(b.get(i + 1), Some(b'/') | Some(b'*')) => {
                Some(skip_js_ws_and_comments(code, i))
            }
            b'/' => None,
            _ if is_js_word_at(b, i, b"tools") => match code_mode_tools_call_open(code, i) {
                Some(open) => return matching_paren(code, open).is_some(),
                None => Some(i + 1),
            },
            _ => Some(i + 1),
        };
        let Some(next) = skipped else {
            return false;
        };
        i = next;
    }
    false
}

/// Byte offset of the `(` that opens the argument list of the
/// `delegate_to_agent` call whose `tools` token sits at `tools_at`. Two
/// accepted accessor shapes (opencode emits the first; the second covers a
/// namespaced client): `tools["codeg-mcp"].delegate_to_agent(` and
/// `tools.codeg_mcp.delegate_to_agent(`.
fn code_mode_tools_call_open(code: &str, tools_at: usize) -> Option<usize> {
    let b = code.as_bytes();
    let mut i = tools_at + b"tools".len();
    i = skip_js_ws_and_comments(code, i);
    match b.get(i) {
        Some(b'[') => {
            i += 1;
            i = skip_js_ws_and_comments(code, i);
            let quote = *b.get(i)?;
            if quote != b'\'' && quote != b'"' {
                return None;
            }
            let end = skip_js_string(code, i)?;
            // A non-empty member name: `tools[""].delegate…` is no call site.
            if end == i + 2 {
                return None;
            }
            i = skip_js_ws_and_comments(code, end);
            if b.get(i) != Some(&b']') {
                return None;
            }
            i = skip_js_ws_and_comments(code, i + 1);
            if b.get(i) != Some(&b'.') {
                return None;
            }
            i = skip_js_ws_and_comments(code, i + 1);
        }
        Some(b'.') => {
            i += 1;
            i = skip_js_ws_and_comments(code, i);
            let end = js_ident_end(b, i);
            if end == i {
                return None;
            }
            i = skip_js_ws_and_comments(code, end);
            if b.get(i) != Some(&b'.') {
                return None;
            }
            i = skip_js_ws_and_comments(code, i + 1);
        }
        _ => return None,
    }
    if !is_js_word_at(b, i, b"delegate_to_agent") {
        return None;
    }
    i = skip_js_ws_and_comments(code, i + b"delegate_to_agent".len());
    if b.get(i) == Some(&b'(') {
        Some(i)
    } else {
        None
    }
}

/// Byte offset of the `)` matching the `(` at `open`, skipping strings,
/// templates, and comments so a `)` inside them can't close the call early.
/// `None` on unbalanced input.
fn matching_paren(code: &str, open: usize) -> Option<usize> {
    let b = code.as_bytes();
    let mut depth: i32 = 0;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'\'' | b'"' => i = skip_js_string(code, i)?,
            b'`' => i = skip_js_template(code, i)?,
            b'/' => match b.get(i + 1) {
                Some(b'/') | Some(b'*') => i = skip_js_ws_and_comments(code, i),
                _ => i += 1,
            },
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Byte offset just past the closing quote of the `'…'`/`"…"` string opening
/// at `open`. Byte-wise: multi-byte UTF-8 continuation bytes never equal an
/// ASCII quote, so `i` only ever lands on boundaries. `None` when the string
/// never closes.
fn skip_js_string(code: &str, open: usize) -> Option<usize> {
    let b = code.as_bytes();
    let quote = b[open];
    let mut i = open + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            c if c == quote => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// Byte offset just past the closing backtick of the template literal opening
/// at `open`, tracking `${ … }` interpolation nesting (with strings, nested
/// templates, and comments inside interpolations). Frame-depth-capped;
/// `None` on unbalanced input.
fn skip_js_template(code: &str, open: usize) -> Option<usize> {
    const MAX_FRAMES: usize = 16;
    enum Frame {
        Content,
        Interp { brace_depth: i32 },
    }
    let b = code.as_bytes();
    let mut stack: Vec<Frame> = vec![Frame::Content];
    let mut i = open + 1;
    while !stack.is_empty() {
        if stack.len() > MAX_FRAMES {
            return None;
        }
        let c = *b.get(i)?;
        match (stack.last_mut()?, c) {
            (Frame::Content, b'`') => {
                stack.pop();
                i += 1;
                if stack.is_empty() {
                    return Some(i);
                }
            }
            (Frame::Content, b'\\') => i += 2,
            (Frame::Content, b'$') if b.get(i + 1) == Some(&b'{') => {
                stack.push(Frame::Interp { brace_depth: 0 });
                i += 2;
            }
            (Frame::Interp { brace_depth }, b'{') => {
                *brace_depth += 1;
                i += 1;
            }
            (Frame::Interp { brace_depth }, b'}') => {
                if *brace_depth == 0 {
                    stack.pop();
                } else {
                    *brace_depth -= 1;
                }
                i += 1;
            }
            (Frame::Interp { .. }, b'\'' | b'"') => i = skip_js_string(code, i)?,
            (Frame::Interp { .. }, b'`') => {
                stack.push(Frame::Content);
                i += 1;
            }
            (Frame::Interp { .. }, b'/') if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && !is_line_terminator_start(b, i) {
                    i += 1;
                }
            }
            (Frame::Interp { .. }, b'/') if b.get(i + 1) == Some(&b'*') => {
                i = code[i + 2..].find("*/").map(|p| i + 2 + p + 2)?;
            }
            _ => i += 1,
        }
    }
    None
}

/// Advance past whitespace and both comment forms. Stops at the first
/// non-ws/non-comment byte (or end of input).
fn skip_js_ws_and_comments(code: &str, mut i: usize) -> usize {
    let b = code.as_bytes();
    loop {
        match b.get(i) {
            Some(c) if c.is_ascii_whitespace() => i += 1,
            Some(b'/') if b.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < b.len() && !is_line_terminator_start(b, i) {
                    i += 1;
                }
            }
            Some(b'/') if b.get(i + 1) == Some(&b'*') => match code[i + 2..].find("*/") {
                Some(p) => i = i + 2 + p + 2,
                None => return b.len(),
            },
            _ => return i,
        }
    }
}

/// True when the byte at `i` begins a JS LineTerminator: LF, CR, U+2028 (LS),
/// or U+2029 (PS). ECMA-262 line comments end at ANY of these — a scanner
/// stopping only at LF would swallow the real code that follows an LS/PS/CR.
fn is_line_terminator_start(b: &[u8], i: usize) -> bool {
    match b.get(i) {
        Some(b'\n' | b'\r') => true,
        Some(0xE2) => {
            b.get(i + 1) == Some(&0x80) && matches!(b.get(i + 2), Some(0xA8 | 0xA9))
        }
        _ => false,
    }
}

/// True when `word` sits at `at` as a standalone JS identifier: the
/// surrounding bytes are not identifier characters (ASCII ident chars, `$`,
/// or any non-ASCII byte — JS identifiers allow Unicode, and treating every
/// non-ASCII byte as an ident char is the safe over-approximation).
fn is_js_word_at(b: &[u8], at: usize, word: &[u8]) -> bool {
    if b.len() < at + word.len() || &b[at..at + word.len()] != word {
        return false;
    }
    let after = at + word.len();
    (at == 0 || !is_js_ident_byte(b[at - 1])) && (after >= b.len() || !is_js_ident_byte(b[after]))
}

fn is_js_ident_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

fn js_ident_end(b: &[u8], at: usize) -> usize {
    let mut end = at;
    while end < b.len() && is_js_ident_byte(b[end]) {
        end += 1;
    }
    end
}

/// True when `raw_input` is an opencode code-mode `execute` payload whose
/// `code` string announces a `delegate_to_agent` call reachable via a `tools`
/// accessor. False for anything else — including other `execute` calls and
/// code that only *mentions* the method inside a string or comment.
fn code_mode_delegation_code(raw_input: &str) -> bool {
    // Cheap pre-gate: any JSON payload carrying a `code` key contains the
    // literal `"code"` bytes, so skipping the parse for payloads that don't
    // keeps this branch free for every non-code-mode tool call.
    if !raw_input.contains("\"code\"") {
        return false;
    }
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw_input) else {
        return false;
    };
    parsed
        .get("code")
        .and_then(|v| v.as_str())
        .is_some_and(code_mode_delegates)
}

#[cfg(test)]
mod tests {
    use super::is_delegation_invocation;

    #[test]
    fn an_assistant_call_is_recognized_by_its_shape() {
        assert!(is_delegation_invocation(
            "some host title",
            Some(r#"{"assistant_id":3,"task":"review"}"#)
        ));
        assert!(is_delegation_invocation(
            "some host title",
            Some(r#"{"arguments":{"assistant_id":"3","task":"review"}}"#)
        ));
        assert!(!is_delegation_invocation(
            "some host title",
            Some(r#"{"assistant_id":3}"#)
        ));
    }

    #[test]
    fn matches_bare_method_in_title() {
        assert!(is_delegation_invocation("delegate_to_agent", None));
        assert!(is_delegation_invocation("Delegate To Agent", None));
        assert!(is_delegation_invocation("delegate-to-agent", None));
    }

    #[test]
    fn matches_mcp_prefixed_method_in_title() {
        assert!(is_delegation_invocation(
            "mcp__codeg-mcp__delegate_to_agent",
            None
        ));
        assert!(is_delegation_invocation(
            "Run mcp__codeg__delegate_to_agent",
            None
        ));
    }

    #[test]
    fn matches_via_raw_input_shape_when_title_is_unrecognized() {
        let raw = r#"{"agent_type":"codex","task":"smoke test"}"#;
        assert!(is_delegation_invocation("Delegate to codex", Some(raw)));
        assert!(is_delegation_invocation("anything", Some(raw)));
    }

    #[test]
    fn matches_via_wrapped_raw_input_shape() {
        // A host that BOTH mangles the title AND wraps the args is still
        // recognized via the wrapper-aware shape check (otherwise it would be
        // missed entirely, not just left unkeyed).
        let wrapped = r#"{"params":{"input":{"agent_type":"codex","task":"t"}}}"#;
        assert!(is_delegation_invocation("some custom verb", Some(wrapped)));
        // Double-encoded args are recognized too.
        let inner = r#"{"agent_type":"codex","task":"t"}"#;
        let double = serde_json::Value::String(inner.to_string()).to_string();
        assert!(is_delegation_invocation("custom", Some(&double)));
    }

    #[test]
    fn rejects_unrelated_tools() {
        assert!(!is_delegation_invocation("write", None));
        assert!(!is_delegation_invocation("agent", None));
        assert!(!is_delegation_invocation("delegate_other_thing", None));
        assert!(!is_delegation_invocation(
            "write",
            Some(r#"{"path":"/tmp/x","content":"y"}"#)
        ));
    }

    // ── opencode 2.x code-mode (`execute` tool) recognition ────────────────

    #[test]
    fn recognizes_opencode_code_mode_execute_call() {
        // opencode 2.x wraps MCP calls in its built-in `execute` tool: the
        // title is "execute" and the real call lives in a JS string under
        // `code`.
        let raw = r#"{"code":"const res = await tools[\"codeg-mcp\"].delegate_to_agent({ agent_type: \"codex\", task: `smoke test` })"}"#;
        assert!(is_delegation_invocation("execute", Some(raw)));
        // Namespaced accessor form.
        let raw2 = r#"{"code":"await tools.codeg_mcp.delegate_to_agent({agent_type:\"codex\",task:`t`})"}"#;
        assert!(is_delegation_invocation("execute", Some(raw2)));
        // Loose whitespace is still the same call site.
        let raw3 = r#"{"code":"tools [ \"codeg-mcp\" ] . delegate_to_agent ( { agent_type: \"codex\", task: `t` } )"}"#;
        assert!(is_delegation_invocation("execute", Some(raw3)));
    }

    #[test]
    fn rejects_code_mode_shapes_that_are_not_calls() {
        // Searching FOR the method is not calling it.
        assert!(!is_delegation_invocation(
            "execute",
            Some(r#"{"code":"const q = tools.search({ query: \"delegate_to_agent\" })"}"#)
        ));
        // A comment mentioning the call shape registers nothing.
        assert!(!is_delegation_invocation(
            "execute",
            Some(r#"{"code":"// tools[\"codeg-mcp\"].delegate_to_agent({agent_type:\"codex\",task:`t`})\nconst x = 1"}"#)
        ));
        // The call shape inside a string literal is data, not code.
        assert!(!is_delegation_invocation(
            "execute",
            Some(r#"{"code":"const s = 'tools[\"codeg-mcp\"].delegate_to_agent({task:`t`})'"}"#)
        ));
        // No `code` field, not JSON, and other tools of the same host.
        assert!(!is_delegation_invocation(
            "execute",
            Some(r#"{"input":"tools[\"codeg-mcp\"].delegate_to_agent({})"}"#)
        ));
        assert!(!is_delegation_invocation("execute", Some("not json")));
        assert!(!is_delegation_invocation(
            "execute",
            Some(r#"{"code":"await tools[\"codeg-mcp\"].get_delegation_status({ handle: \"h\" })"}"#)
        ));
    }

    #[test]
    fn code_mode_recognition_is_scoped_to_the_execute_tool() {
        // Another tool's `code` argument — a Playwright script that mocks the
        // call, say — is no delegation: registering it would let a real
        // delegation with the same key claim its id.
        let raw = serde_json::json!({
            "code": "async page => { const tools = {'codeg-mcp': {delegate_to_agent: async x => x}}; await tools['codeg-mcp'].delegate_to_agent({agent_type:'codex',task:'review'}); }"
        })
        .to_string();
        for title in ["mcp__playwright__browser_run_code", "browser_run_code", ""] {
            assert!(!is_delegation_invocation(title, Some(&raw)), "title {title:?}");
        }
        assert!(is_delegation_invocation("execute", Some(&raw)));
        assert!(is_delegation_invocation(" Execute ", Some(&raw)));
    }
}
