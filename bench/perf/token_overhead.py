#!/usr/bin/env python3
"""Static token-overhead report for Codeg's Claude path.

This is deliberately model-free: it reads the embedded MCP tool schema and the
context caps in the tree, so it can run on CI and in a review without spending
a token. It answers two questions:

  * how many model calls one user turn costs, and
  * how many bytes (and rough tokens, at 4 bytes/token) Codeg adds to a turn.

Run from the repository root:

    python3 bench/perf/token_overhead.py
    python3 bench/perf/token_overhead.py --context-tokens 30000 --turns 100
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCHEMA = REPO / "src-tauri/apps/codeg-mcp/src/tool_schema.json"

# The feature groups a normal Claude coding session gets by default. The
# companion hides every other group (browser/computer/personal agent) unless
# its setting is on; see companion.rs `CompanionFeatures::allows_tool`.
GROUPS = {
    "delegation": [
        "delegate_to_agent",
        "get_delegation_status",
        "cancel_delegation",
        "resume_delegation",
        "steer_delegation",
    ],
    "feedback": ["check_user_feedback"],
    "ask": ["ask_user_question"],
    "sessions": ["get_session_info"],
    "browser": [
        "browser_list_tabs",
        "browser_open_tab",
        "browser_navigate",
        "browser_close_tab",
        "browser_snapshot",
        "browser_console_messages",
        "browser_screenshot",
        "browser_click",
        "browser_hover",
        "browser_type",
        "browser_press_key",
        "browser_select_option",
    ],
    "computer": [
        "computer_list_apps",
        "computer_list_windows",
        "computer_launch_app",
        "computer_screenshot",
        "computer_snapshot",
        "computer_verify",
        "computer_click",
        "computer_drag",
        "computer_scroll",
        "computer_type",
        "computer_press_key",
        "computer_hold_key",
        "computer_set_value",
        "computer_restore",
        "computer_invoke_menu",
        "computer_set_window_frame",
        "computer_clipboard_read",
        "computer_clipboard_write",
    ],
}

# Caps that matter to the per-turn budget. The "before" values are what
# upstream main allowed; the branch caps the aggregate extension context and
# the assistant brief.
EXTENSION_CONTEXT_CAP_BYTES_BEFORE = 32 * 1024  # per extension, no aggregate
EXTENSION_CONTEXT_CAP_BYTES = 8 * 1024  # aggregate across extensions
ASSISTANT_BRIEF_MAX_CHARS_BEFORE = 20_000
ASSISTANT_BRIEF_MAX_CHARS = 8 * 1024
TOOL_RESULT_PARSE_CAP_CHARS = 256 * 1024


def bytes_of(tools: dict[str, int], names: list[str]) -> int:
    return sum(tools.get(name, 0) for name in names)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--context-tokens", type=int, default=20_000,
                    help="conversation prefix the prediction request re-reads")
    ap.add_argument("--turns", type=int, default=100,
                    help="turns used for the saved-token estimate")
    args = ap.parse_args()

    raw = json.loads(SCHEMA.read_text())
    tools = {t["name"]: len(json.dumps(t)) for t in raw}
    used = set()

    print("MCP tool schema (compact JSON bytes; ~4 bytes/token)")
    for group, names in GROUPS.items():
        used.update(names)
        size = bytes_of(tools, names)
        print(f"  {group:14s} {len(names):2d} tools {size:6d} B  ~{size // 4:5d} tok")
    personal = [name for name in tools if name not in used]
    size = sum(tools[name] for name in personal)
    print(f"  {'personal_agent':14s} {len(personal):2d} tools {size:6d} B  ~{size // 4:5d} tok")
    print(f"  {'full schema':14s} {len(tools):2d} tools {sum(tools.values()):6d} B  "
          f"~{sum(tools.values()) // 4:5d} tok")

    coding = bytes_of(tools, GROUPS["delegation"] + GROUPS["feedback"] +
                      GROUPS["ask"] + GROUPS["sessions"])
    print(f"\nDefault Claude coding session schema: {coding} B ~{coding // 4} tok")
    print(f"Extension hidden context per prompt: {EXTENSION_CONTEXT_CAP_BYTES} B "
          f"~{EXTENSION_CONTEXT_CAP_BYTES // 4} tok total "
          f"(before: {EXTENSION_CONTEXT_CAP_BYTES_BEFORE // 1024} KiB per extension, no aggregate)")
    print(f"Assistant brief per delegation resume: {ASSISTANT_BRIEF_MAX_CHARS} chars "
          f"~{ASSISTANT_BRIEF_MAX_CHARS // 4} tok "
          f"(before: {ASSISTANT_BRIEF_MAX_CHARS_BEFORE:,} chars)")
    print(f"Parsed tool-result cap (RAM, not prompt): {TOOL_RESULT_PARSE_CAP_CHARS} chars (new)")

    print("\nModel calls per user turn (Claude)")
    print("  before: 2  (main turn + predicted-next-prompt)")
    print("  after:  1  (predicted-next-prompt is opt-in, default off)")
    saved = args.turns * (args.context_tokens + 100)
    print(f"\nPrediction requests removed over {args.turns} turns: {args.turns}")
    print(f"Tokens a prediction re-reads over {args.turns} turns at a "
          f"{args.context_tokens}-token prefix: ~{saved:,} (cache-read + ~100 output/thinking)")
    print("The transcript ledger cannot see prediction calls; provider billing can.")


if __name__ == "__main__":
    main()
