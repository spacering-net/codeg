//! How a `delegate_to_agent` call looks on the wire: the wrapper keys hosts
//! nest tool arguments under, the title/argument shape check
//! (`is_delegation_invocation`), and the structural scanner for opencode's
//! code-mode `execute` scripts. Pure functions over strings and JSON.
//!
//! Split out of `acp::lifecycle` for the crate layering: the live broker
//! registration there and the history replay in `commands::conversation_ops`
//! (which lives in a lower crate) must recognize a delegation call the same
//! way. `acp::lifecycle` re-exports `is_delegation_invocation` and
//! `ARGS_WRAPPER_KEYS`, so their old paths keep working.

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
/// Direct port of the frontend `findDelegationArgs` (`delegated-sub-thread.tsx`):
/// same wrapper keys, same depth-4 cap, same "first object with a delegation
/// field wins" rule. Keeping the walkers symmetric means a `raw_input` the card
/// can render into a task line is the same `raw_input` the broker can build a
/// correlation key from — so a host that wraps its ACP tool-call args (e.g.
/// Codex packs them under `params.input`; some relays double-encode the blob)
/// still gets a *keyed* pending entry instead of silently degrading to
/// FIFO/synthetic correlation, which is the exact failure the keyed-retention
/// fix exists to prevent.
pub(crate) fn find_delegation_args(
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
/// This is also the replay-side gate: `commands::conversations::inject_delegation_meta`
/// reuses it so a persisted tool block whose title/args (or opencode `code`)
/// shape would have been registered live gets historical meta on reload —
/// live and cold-start recognition stay identical by construction.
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
    // call, say — must not register, or a real delegation with the same key
    // could claim its id.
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
/// and the ACP announcement is `{title: "execute", raw_input: {"code": "<js>"}}`.
/// Neither earlier branch of [`is_delegation_invocation`] matches — the title
/// carries no `delegate_to_agent`, and the args live inside a JS string
/// invisible to [`find_delegation_args`] — so the call never registered, the
/// round-trip fell back to a synthetic `delegation-<uuid>`, and the child's
/// status/result had no parent card to bind to.
///
/// The recognizers below parse the `code` string with a small structural JS
/// scanner rather than regexes, and are STRICT about what counts as a call:
/// `tools` must be a standalone identifier reaching `delegate_to_agent(`
/// through a real accessor (`tools["codeg-mcp"].…` or `tools.<ns>.…`), and
/// the scan skips strings, template literals, and comments, so a task text
/// *quoting* such a call (or a comment mentioning one) cannot register a
/// phantom delegation.
///
/// Extraction is conservative in the same direction: any ambiguity
/// (interpolation, an unknown escape, an ESCAPED quoted `task`, a value that
/// continues past its literal (`"a" + b`, `` `a`.trim() ``), a present but
/// unreadable `working_dir`, an `assistant_id` in any spelling (quoted,
/// computed, spread-in), spread or computed-key syntax, a conditional, a
/// shorthand or Unicode-escaped argument key, non-ASCII code between the
/// properties, an argument that is not exactly one object literal,
/// unbalanced syntax) degrades to NO key — the pre-existing unkeyed path
/// (post-budget FIFO claim) — rather than a WRONG keyed one. Template values
/// are read as the runtime would cook them (escapes decoded, bare CR/CRLF
/// TV-normalized to LF, U+2028/U+2029 preserved verbatim), so the key
/// matches what the MCP listener receives.
/// An escape-free quoted `task` is accepted: with no backslash present, the
/// evaluated value is exactly the source text (reviewed deviation from plan
/// v2's blanket "quoted task → no key").
///
/// Only the FIRST call site is read, and one `execute` owns one tool-call id,
/// so a script that delegates several times binds at most one child to its
/// card; the others fall back to synthetic ids. Keying that first site is only
/// right when it is the call that runs, so a script with several sites is
/// keyed only when its first one provably runs first (see
/// [`CodeModeCallSite::readable`]); otherwise — and whenever the first call
/// can't be keyed (a loop over a variable task, say) — which of several
/// CONCURRENT calls claims the id is first-come, the same unkeyed FIFO every
/// other host's unparseable call gets.
///
/// The first `delegate_to_agent(` call reached via a `tools` accessor in real
/// (non-string, non-comment) JS.
pub(crate) struct CodeModeCallSite {
    /// Byte offset of the `(` opening the call's arguments.
    pub(crate) open: usize,
    /// Byte offset of the matching `)`.
    pub(crate) close: usize,
    /// Whether this call's arguments may be read as the delegation's: it is
    /// the only call site in a scan that reached the end of the script, or it
    /// provably runs before any other — at brace depth 0, outside any
    /// parameter list or destructuring pattern, with nothing before it that
    /// branches, defers or hides code (`if`/`else`/`switch`/`for`/`while`/
    /// `do`/`catch`/`yield`/`function`, `?`, `&&`, `||`, `=>`, a `${…}`). A
    /// first site in a dead or conditional branch (`if (false) { …decoy… }
    /// …real…`) is otherwise read while a later one runs, minting a key no
    /// round-trip claims; a call inside a `${…}` after it is one the count
    /// cannot see.
    pub(crate) readable: bool,
}

/// Locate the first code-mode delegate call in `code`. `None` when the code
/// exceeds the scan cap, is structurally unbalanced before the call, names no
/// such call, or holds a `/` that is neither a comment nor inside a string
/// BEFORE the call: a regex literal is indistinguishable from division to
/// this scanner, and its body can carry the quote, backtick or `//` that
/// desynchronizes everything after it (`/'/` opens a "string" that skips the
/// real call and closes in a later comment, which then reads as code).
pub(crate) fn code_mode_call_site(code: &str) -> Option<CodeModeCallSite> {
    // A heuristic scan cap in UTF-8 bytes — the TS mirror measures the same.
    const MAX_CODE_BYTES: usize = 1 << 20;
    if code.len() > MAX_CODE_BYTES {
        return None;
    }
    let b = code.as_bytes();
    let mut i = 0usize;
    let mut depth: i32 = 0;
    // The `(` / `[` groups open at `i`, innermost last.
    let mut groups: Vec<u8> = Vec::new();
    let mut branched = false;
    let mut first: Option<(usize, usize)> = None;
    let mut runs_first = false;
    // How many groups enclosing the first site have yet to close. Each must
    // close as a call, a grouping or an array — not as an arrow's parameter
    // list (`(x = …call…) => x`) or a destructuring pattern (`[a = …call…] =
    // xs`), whose defaults run only when a value is missing.
    let mut enclosing = 0usize;
    let mut sites = 0usize;
    // Whether the scan for further call sites reached the end of the script.
    let mut counted = true;
    while i < b.len() {
        match b[i] {
            quote @ (b'\'' | b'"' | b'`') => {
                let end = if quote == b'`' {
                    skip_js_template(code, i)
                } else {
                    skip_js_string(code, i)
                };
                // Unbalanced: before the first site no call can be found
                // (`first?` gives up); after it, only the count is lost.
                let Some(end) = end else {
                    first?;
                    counted = false;
                    break;
                };
                // A `${…}` runs code the scan skips: a call in it is one the
                // count cannot see, and before the first site it may run first.
                if quote == b'`' && code[i..end].contains("${") {
                    counted = false;
                    if first.is_none() {
                        branched = true;
                    }
                }
                i = end;
            }
            b'/' if matches!(b.get(i + 1), Some(b'/') | Some(b'*')) => {
                i = skip_js_ws_and_comments(code, i);
            }
            // Division or a regex: before the first site it may have
            // desynchronized the search itself; after it, only the count.
            b'/' => {
                first?;
                counted = false;
                break;
            }
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
            }
            b'(' | b'[' => {
                groups.push(b[i]);
                i += 1;
            }
            close @ (b')' | b']') => {
                groups.pop();
                i += 1;
                if enclosing > groups.len() {
                    enclosing = groups.len();
                    let next = skip_js_ws_and_comments(code, i);
                    let after = (b.get(next).copied(), b.get(next + 1).copied());
                    let parameters = close == b')' && after == (Some(b'='), Some(b'>'));
                    let pattern = close == b']'
                        && after.0 == Some(b'=')
                        && !matches!(after.1, Some(b'=') | Some(b'>'));
                    if parameters || pattern {
                        runs_first = false;
                    }
                }
            }
            b'?' => {
                branched = true;
                i += 1;
            }
            b'&' | b'|' if b.get(i + 1) == Some(&b[i]) => {
                branched = true;
                i += 2;
            }
            b'=' if b.get(i + 1) == Some(&b'>') => {
                branched = true;
                i += 2;
            }
            _ if CODE_MODE_BRANCH_KEYWORDS
                .iter()
                .any(|k| is_js_word_at(b, i, k)) =>
            {
                branched = true;
                i += 1;
            }
            _ if is_js_word_at(b, i, b"tools") => {
                let Some(open) = code_mode_tools_call_open(code, i) else {
                    i += 1;
                    continue;
                };
                let Some(close) = matching_paren(code, open) else {
                    // As for an unbalanced string above.
                    first?;
                    counted = false;
                    break;
                };
                sites += 1;
                if first.is_none() {
                    first = Some((open, close));
                    runs_first = depth == 0 && !branched;
                    enclosing = groups.len();
                }
                i = close + 1;
            }
            _ => i += 1,
        }
    }
    let (open, close) = first?;
    // A group around the first site that never closed in the scan could
    // still be a parameter list or a pattern.
    let runs_first = runs_first && enclosing == 0;
    Some(CodeModeCallSite {
        open,
        close,
        readable: runs_first || (sites == 1 && counted),
    })
}

/// Keywords that make what follows them conditional, repeated or deferred
/// (see [`CodeModeCallSite::readable`]); `function` defers its body and its
/// parameter defaults alike.
const CODE_MODE_BRANCH_KEYWORDS: [&[u8]; 9] = [
    b"if", b"else", b"switch", b"for", b"while", b"do", b"catch", b"yield", b"function",
];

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
    matching_close(code, open, b'(', b')')
}

/// Byte offset of the `close` matching the `open_byte` at `open`, skipping
/// strings, templates, and comments. `None` on unbalanced input.
pub(crate) fn matching_close(code: &str, open: usize, open_byte: u8, close: u8) -> Option<usize> {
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
            c if c == open_byte => {
                depth += 1;
                i += 1;
            }
            c if c == close => {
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
pub(crate) fn skip_js_string(code: &str, open: usize) -> Option<usize> {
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
pub(crate) fn skip_js_template(code: &str, open: usize) -> Option<usize> {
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
pub(crate) fn skip_js_ws_and_comments(code: &str, mut i: usize) -> usize {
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
pub(crate) fn is_js_word_at(b: &[u8], at: usize, word: &[u8]) -> bool {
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
        .is_some_and(|code| code_mode_call_site(code).is_some())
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
