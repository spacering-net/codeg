# Codeg performance and token optimization plan

**Status:** draft for review · **Date:** 2026-12-11
**Scope:** upstream `spacering-net/codeg` `main` (`11430e6`) plus the local
`bench/perf` harness.
**Companion skills:** `.claude/skills/codeg-performance`,
`codeg-perf-measure`, `codeg-agent-memory`, `codeg-ui-render`,
`codeg-token-budget`, `codeg-data-wire`.

## 0. TL;DR

The measured cost is dominated by two things, not by the Rust business logic:

1. **Warm agent process trees.** Each connected ACP session owns a
   `claude`/`node`/`codeg-mcp` tree of roughly 250–300 MiB PSS. The heavy
   baseline (16 sessions) measured 47 agent processes, 2.2 GiB PSS, and a
   7.0 GiB cgroup. A fresh, untouched workspace still auto-connects one agent
   (~202 MiB).
2. **The WebView.** WebKitGTK is ~300 MiB PSS at idle and ~580 MiB under load;
   the idle UI repaints continuously (render engine busy in 97 % of sampled
   ticks, ~5.8 compositor + ~1.9 Skia wakeups/s).

Token spend is dominated by a **hidden extra model call after every turn**:
predicted-next-prompt runs for every ordinary composer by default and is not
written to the transcript, so the token dashboard cannot see it. Secondary
costs are extension hidden context repeated every prompt, the assistant brief
re-sent on every delegation resume, and long interactive sessions with no
Codeg-side compaction budget. Codeg already records per-turn `input`, `output`,
`cache_creation`, and `cache_read` in `token_usage_turn`; use that ledger plus
a provider-side counter for the hidden calls.

The plan is: **measure → make lifetime lazy and bounded → make repaint
event-driven → bound the wire → remove hidden per-turn calls and cap context →
gate it in CI.**

## 1. Targets

Reference machine: Linux 7.0, 20 CPUs (i9-12900H), 15 GiB RAM, Wayland,
WebKitGTK 2.52, Intel i915 rendering (RTX A2000 idle). Measure with
`bench/perf/measure.py`; release vs release, quiet host, medians.

| Scenario | Current | Target | Hard limit |
| --- | --- | --- | --- |
| Fresh idle, nothing touched | 674 MiB PSS / 1036 MiB cgroup | **≤ 350 MiB PSS (stretch 300) / ≤ 600 MiB cgroup** | agents 0 |
| Idle render | 97 % engine busy, 7.8 wakeups/s | **0 continuous render, < 20 wakeups/s, < 5 % engine** | no idle animation |
| 15 open sessions (3 assistants × 5), untouched 10 min | extrapolated 4–6 GiB PSS / up to 12 GiB cgroup | **≤ 2 GiB PSS (≤ 3 warm agents)** | 3 GiB PSS / ≤ 6 warm |
| 3 sessions streaming | 3.1 GiB PSS (16 sessions) / UI 845 MiB | **≤ 3 GiB total, UI ≤ 600 MiB** | no dropped interaction frame |
| Resume a suspended thread | 3-min sweep may kill; reconnect path exists | **first paint < 150 ms, usable < 750 ms** | no lost state |
| Wire | unbounded snapshots possible | **bounded pages/rows/bytes; no raw tool bodies in snapshots** | CI ceiling |
| Tokens | not budgeted, hidden per-turn prediction | **static overhead budget; no hidden per-turn calls by default; cache_read dominant after turn 1** | no unbudgeted background call |

The 3 GiB figure is honest for **3 active + 12 suspended** sessions. With one
OS process per session at ~250–300 MiB PSS, each warm session costs a quarter
of a gigabyte; fifteen *simultaneously streaming* agents cannot fit in 3 GiB
without process multiplexing. The plan therefore caps warm agents (3 by
default, 6 hard), queues/suspends the rest, and shows the state in the UI.

## 2. Measurement and definition of done

See `.claude/skills/codeg-perf-measure`. In short:

- Extend `bench/perf/measure.py` with first-class scenarios: `idle`,
  `idle-15`, `stream-3`, `switch`, `soak`, `resume`, `wire`.
- Add per-session process attribution (PID → ACP session/conversation), wire
  byte counters, a frontend commit/render probe, and a token-overhead probe.
- Every optimization lands with before/after JSON, the scenario, and the
  threshold it improves. A win without a measurement is not a win.
- Report both **PSS** and **cgroup**, because cgroup includes page cache,
  shmem, and GPU buffers and is what the user actually feels.

**Definition of done for the programme:** the targets in §1 pass on the
reference machine, the guardrails in §6 hold, and the CI gates in §7 are live.

## 3. Cost model

From `bench/perf/baseline/*.json`:

- **Idle:** app 156 MiB, WebKit 315 MiB, one auto-connected agent stack
  202 MiB (`claude` 132 + `node` 69 + `codeg-mcp` 1.5), total 674 MiB PSS;
  cgroup 1036 MiB. Render engine busy 97 % of ticks.
- **Heavy (16 sessions):** app 264 MiB, WebKit 583 MiB, agents 2234 MiB across
  47 processes (each `claude` 180–244 MiB, `node` 60–91 MiB, 10 `codeg-mcp`),
  total 3083 MiB PSS; cgroup 7056 MiB with 1750 MiB swap; Skia 76 % CPU,
  compositor 38 % CPU.
- **Scaling:** RAM tracks *warm sessions*. The backend idle sweep
  (`idle_sweep.rs:13-36`, 180 s default) works, but the frontend keepalive
  touches **every tab in the open scope** every 30 s
  (`acp-connections-context.tsx`, `heldOpenKeys` from `layout.tsx`), so once a
  tab has connected it is warm forever. There is no max live sessions, LRU, or
  memory budget anywhere.
- **Drafts auto-connect:** any active tab with a `workingDir` connects,
  including a draft with no `session_id` (`use-connection-lifecycle.ts:315-346`;
  dedup is skipped when `session_id` is `None`, `manager.rs:1208-1214`). A
  fresh, empty workspace therefore pays ~202 MiB before the first send.
- **MCP fan-out:** every session gets its own `codeg-mcp` and its own copy of
  every eligible user MCP server (`connection.rs:10833-10877`), with no count
  cap. The companion schema is 78 tools, ~55–58 KB compact (87 KB file)
  (`tool_schema.json`; the test cap is 56,000 bytes).
- **Background spawners:** automations, the work-task engine, personal-agent
  dispatch, and delegation can start full agent trees without a user click
  (`manager.rs` comment at `external_restore_lock`; engines listed in §WS1).
- **Unbounded Rust caches:** the delegation completed-result cache defaults to
  **512 MB** with `0` meaning unlimited (`delegation/broker.rs:86-94`);
  `spawn_locks` keeps one entry per session ever seen (`manager.rs:510`); the
  internal bus retains 4096 envelopes (`internal_bus.rs:28,39`).

This is why the first two workstreams are lifetime and rendering, not
micro-optimizations.

## 4. Workstreams

### WS1 — Agent lifecycle: lazy, suspendable, bounded

**Problem.** One ACP connection = one agent process tree. For Claude that is
~3 processes: the `claude-agent-acp` Node adapter, the native `claude` CLI, and
one per-session `codeg-mcp` (`registry.rs:4078-4085`, `acp.rs:2788`,
`connection.rs:2912`, `agent_process.rs:375`); 47 processes / 16 sessions ≈ 2.9
matches exactly. Each connection also gets every eligible user MCP server
(`connection.rs:10833-10877`, no count cap), so the tree is larger than the
three-process baseline.

The backend sweep (`idle_sweep.rs:19-36`, `manager.rs:1428`) is defeated by the
frontend: the keepalive touches **every tab in the open scope** every 30 s
(`acp-connections-context.tsx:7613-7650`; `heldOpenKeys` is every tab in scope,
`layout.tsx:165-173`; `constants.ts:7`). Once a tab has connected it is warm
forever. There is **no max live sessions, LRU, memory budget, or eviction**.
Drafts auto-connect too: an active tab with a `workingDir` connects even with no
`session_id` (`use-connection-lifecycle.ts:315-346`; dedup is skipped when
`session_id` is `None`, `manager.rs:1208-1214`), so an empty workspace pays
~202 MiB before the first send. Background engines add full trees: personal
dispatch (`dispatch.rs:1855`), work-task round (`work_task/engine.rs:1753`),
automation (`automation/engine.rs:528`), delegation (`delegation/spawner.rs`),
one-shot text (`one_shot.rs:133`).

The reconnect path already exists: after a sweep, focus calls
`connConnect(... sessionId ...)` (`use-connection-lifecycle.ts:315-346`), and
the resume→load→new chain is in `connection.rs:11041-11049`. The work is
therefore **policy + UX + warm-pool budgeting**, not a new protocol.

**Changes.**
1. **Lazy drafts:** do not auto-connect until the first send (or an explicit
   "Connect"). Keep first send one-click and show connection progress. Saves
   the 202 MiB idle workspace and every abandoned draft.
2. **Warm-tab LRU:** keepalive touches only the active tab + N most-recently-
   used tabs (default 3) + any busy tab; stop touching the rest so the backend
   sweep reclaims them. Returning to a swept tab reconnects with the stored
   `sessionId`; identity is already captured before removal
   (`acp-connections-context.tsx:7722-7725`).
3. **Global cap:** `CODEG_ACP_MAX_LIVE_SESSIONS` (default 6 desktop), evicting
   LRU *idle* connections first through `release_idle` and respecting
   `teardown_blocker` (`manager.rs:697-733`). Queue/deny a spawn beyond the cap
   with a visible UI state.
4. **Explicit suspend/resume:** add a "sleeping" state. Suspend = `session/close`
   when advertised, then kill the tree; resume uses the existing
   resume→load→new chain with capability flags from `connection.rs:10724-10754`.
   Never suspend `Prompting`, a pending permission/question/plan, background
   work, Remote Control, in-flight delegation, or an unsaved draft. Prewarm on
   hover. If an agent advertises neither resume nor load, keep it warm and say
   so.
5. **Shared MCP:** one codeg-owned HTTP MCP server (or a UDS daemon plus a small
   stdio shim for agents without HTTP MCP) keyed by the existing per-launch
   token, moving feature gating/extension tools server-side. This removes one
   process and ~10–30 MB per session and speeds spawn. Do not share a process
   carrying per-session permissions/credentials.
6. **Bound auxiliary state:** lower the delegation completed-result cache from
   512 MB to 64 MB and forbid `0` (unlimited) (`delegation/broker.rs:86-94`);
   prune `spawn_locks` (`manager.rs:510`); release terminals and streaming
   buffers at turn end.
7. **Budgets:** per-agent memory estimate, total warm cap, terminal scrollback,
   stderr tail, event buffers, background spawn cap. On Linux, run agent
   subtrees in a systemd scope with CPU/IO weight and `MemoryHigh/MemoryMax`
   (T3: `agentScope.ts`); enforce the budget by evicting LRU idle sessions, not
   by a mid-turn SIGKILL.
8. **Containment:** normal agents currently use plain `cmd.spawn()`
   (`ext_agent.rs:208`, `agent_process.rs:484`); process-group/Job-Object
   spawning exists only for extensions (`ext_agent.rs:223`,
   `process_tree.rs:490-523`). Use `spawn_owned` for all agents so
   `kill_tree` is reliable and orphans cannot escape; wire the already-declared
   Job memory limits.
9. **Do not pool agent processes.** ACP permits multiple sessions per
   connection, but Codeg's permissions, MCP token, terminal runtime, and
   reconnect semantics are per connection, and adapter multi-session support is
   unverified. Suspension gives the same memory win at far lower risk.

**Expected.** Idle agents 202 MiB → 0; 15 untouched sessions from ~4.5 GiB →
≤ 2 GiB (≤ 3 warm, hard 3 GiB / 6 warm); heavy cgroup bounded; first-send
latency unchanged.

**Risks.** 1–3 s resume latency; agents without resume/load lose in-process
context; selectors may be absent until connect; must not reap busy/background/
Remote-Control sessions; the cap must be backend-global across windows.
Mitigate with per-agent capability flags, a keep-warm fallback, and state
assertions in tests.

**Verification.** `idle-15`, `stream-3`, `resume`, `soak`; kill an agent and
confirm the session resumes with transcript, cwd, model, permissions, tools.

### WS2 — WebView and rendering

**What is *not* the problem (verified).** i18n is already lazy: `en.json` is
static and other locales are dynamic imports (`src/i18n/messages.ts:2-47`).
Heavy embeddings are already lazy (`streamdown-plugins.ts:174-221`); Shiki core
is small and warmed early (`heavy-plugins-warmup.tsx:32-73`). There is one
WebSocket, not one per tab (`web-transport.ts:468-518`), and the service worker
is web-only (`service-worker.ts:49-55`).

**Problem.** The 315 MiB is a keep-alive architecture, not one leak:

- **Every open conversation tab stays mounted, in every folder**, hidden with
  `visibility:hidden` (`conversation-detail-panel.tsx:3754-3773,3866-3874,3990`;
  `workspace/layout.tsx:267-287`). Each tab keeps a full Tiptap/ProseMirror
  composer (`conversation-detail-panel.tsx:3130-3182`,
  `rich-composer.tsx:398`), its loaded history and `localTurns`
  (`conversation-runtime-store.ts:154-200,356-362`), transcript insights with
  full diff strings in nav entries (`transcript-insights-store.ts:326-354`,
  `message-nav-entries.ts:77-93`), base64 images rebuilt as `data:` URLs and
  decoded to bitmaps (`types.ts:190-235`,
  `user-image-attachments.tsx:46,72`), Monaco models with undo state
  (`monaco-model-context.tsx:29-51`), every terminal
  (`terminal-panel.tsx:72-89`), and extension iframes while the aux panel is
  open (`aux-panel.tsx:368-378,534-556`). Memory is linear in *tabs ever
  opened*, and images/Monaco are superlinear.
- **Idle repaint is timer-driven.** While a turn is live, `LiveTurnStats`
  re-renders every second (`live-turn-stats.tsx:371-383`), the tok/s gauge
  samples every 500 ms (`use-token-output-speed.ts:19,96-124`), each live
  activity row shares a 1 Hz clock (`use-live-elapsed.ts:16-39`), and the runs
  chip ticks at 1 Hz (`live-runs-chip.tsx:456`). A turn stalled on a tool or
  permission is "idle" to the user but commits 3–4 times/s.
- **Terminals blink forever.** Every terminal tab is mounted and initialized
  whether or not the panel is open (`terminal-panel.tsx:72-89`; the panel is
  size 0 when closed, `layout.tsx:1381-1386`); xterm starts with
  `cursorBlink: true` (`terminal-view.tsx:307`) and the init effect is not
  visibility-gated. ~1.9 blink/s per terminal matches the measured Skia rate.
- **Infinite spinners are exempt from the hidden-tab pause**
  (`globals.css:3141-3166` keeps `animate-spin`/`motion-spin*` running); every
  live activity rail (`rail-icon.tsx:155,164,203`) and running sidebar card
  (`sidebar-conversation-card.tsx:710`) spins, and hidden tabs that were
  streaming keep those nodes.
- **Wallpaper blur:** `backdrop-filter: blur(8px)` on sidebar/panels/tabs/
  terminal (`globals.css:1338-1377,1609`), with animated GIF/APNG/WebP
  backgrounds allowed (`workspace-background.ts:27-30`).

**Changes.**
1. **Tiered hydration:** mount a lightweight shell for tabs never shown;
   hydrate composer + transcript on first show; keep the active tab plus a
   small LRU hydrated and unmount the rest. Runtime/connection state already
   lives outside the component, so remount is cheap; persist scroll offsets,
   IME state, and drafts.
2. **Terminals:** initialize xterm only after the panel is first opened; on
   close, dispose the renderer (keep the PTY in the backend) and replay the
   snapshot on reopen; blink only the focused, visible terminal; cap scrollback.
3. **One idle clock:** a single shared 1 Hz `useSyncExternalStore` tick for
   elapsed/stats/runs; compute tok/s from streamed counts on the same tick
   (drop the 500 ms timer); skip `setState` when the label is unchanged; stop
   entirely when the surface is not visible.
4. **Pause all infinite motion on hidden/occluded tabs**, including spinners
   and rings; gate `RailIcon`/sidebar spinners on `isActive/isVisible`; use the
   existing `useSyncedSpin` to re-phase on show.
5. **Evict hidden-tab retention:** keep only the tail window of `detail.turns`
   for hidden tabs; retract transcript insights on hide; keep paths (not full
   diff strings) in nav entries and fetch on demand.
6. **Images:** memoize one `blob:` URL per image and revoke on unmount; do not
   rebuild `data:` URLs per render; avoid holding both base64 and decoded
   bitmaps for inactive history.
7. **Extensions:** unmount/suspend iframe bodies when the aux tab is not
   selected (placeholder + scroll restore); cap concurrent frames.
8. **Wallpaper:** disable backdrop blur while animating or streaming a large
   transcript; cap the radius; prefer a static background.
9. **Warmup:** move Shiki warmup from idle-after-start to first conversation
   open.

**Expected.** Idle WebKit 315 → ≤ 250 MiB with a realistic tab set (stretch
200 with one tab); idle commits and engine busy → 0; heavy UI CPU materially
lower; no dropped interaction frames.

**Risks.** Unmounting hidden tabs can lose scroll/IME/draft state — move state
out of React and extend `group-shell-reconciliation.test.tsx`; terminal blink
is UX, so keep it for the focused visible terminal; pausing spinners can
desync phases (`useSyncedSpin`); blob URLs can regress export/print; do not
switch live tabs to `display:none`/`content-visibility` without solving
stick-to-bottom scroll reset.

**Verification.** Bisect terminal open/closed, composer focus/blur, PA panel
hidden, wallpaper off, animations off; run 1/5/10/20 tabs and plot PSS, idle
commits, compositor wakeups; assert hidden tabs produce zero commits during
streaming; run with `prefers-reduced-motion`.

### WS3 — Data layer and event wire

**Problem.** SQLite is not the driver (pool 5, ~8 MB `cache_size`, WAL,
`synchronous=NORMAL`, `db/mod.rs:96-107`). The dominant Rust risk is
**whole-transcript parsing on every detail/page/outline request and token-usage
pass**, with full tool bodies and base64 images retained in the domain model
and serialized:

- Claude detail reads the whole JSONL, splits every line, and accumulates every
  message (`parsers/claude.rs:2901-2931`); the turn window is applied *after*
  the full parse (`src-tauri/src/commands/conversations.rs:1481-1491`); older
  pages and the outline re-parse the file again (`:1597-1604,1629-1635`).
- `ContentBlock` stores full tool output and base64 image `data`
  (`models/message.rs:114-195`); Claude's tool-result path does not truncate
  (`claude.rs:3117-3125`); live snapshots warn that images can be multi-MB
  (`session_state.rs:109-113`).
- Three 4096-deep broadcast channels (`event_stream.rs:13,67`,
  `internal_bus.rs:42,48`, `event_bridge.rs:39`), per-client JSON
  serialization (`web/ws.rs:169,193`), every ACP event emitted to **every**
  window (`acp/emit.rs:134`), one event per content chunk, and a full snapshot
  with images on lag. Good news: cumulative `raw_output` is capped/delta-diffed
  (`connection.rs:14591-14700`); content/thinking deltas are not.
- Workspace watching debounces 300 ms and caps 2,000 paths, but structural
  changes emit a full `TreeReplace` (`workspace_state/mod.rs:1010-1015`) and 24
  recent events per root can retain multiple full trees.
- Unbounded auxiliary retention: global summary cache
  (`parsers/summary_cache.rs:93,191`), CLI run logs at 10,000 events × 200
  settled runs (`cli_run/service.rs:70-74`), and the 512 MB delegation cache.
- Background clocks: automation 30 s, work-task 15/30 s, personal-agent 5 s
  liveness, host repush 10 s, history 60 s, usage sync 2/15 min
  (`automation/engine.rs:54-61`, `work_task/engine.rs:93-98`,
  `personal_agent/engine.rs:74-76,973-979`, `overview.rs:50-51`). Individually
  cheap; usage sync and history can start full parses while the user works.

**Changes.**
1. **Window at the parser:** read the JSONL tail / stop after N turns for
   detail and pages; `LIMIT/OFFSET` for SQLite-backed agents. Claude/Codex
   files are append-only, so reverse/seek is viable. Apply the window *before*
   accumulating content.
2. **Turn index:** a SQLite table or on-disk sidecar
   `(conversation_id, turn_index, byte_offset, len, timestamp, usage)` written
   incrementally, so detail/pages/outline read only the requested range.
3. **Body budget:** details/snapshots carry previews + `body_ref`; full tool
   bodies and images are fetched on expansion. At minimum cap tool output
   (e.g. 16 KB tail + sidecar ref) and downscale images, with explicit
   `truncated`/`body_ref` fields.
4. **LRU detail cache:** one parsed-detail cache keyed by
   `(conversation_id, transcript_watermark)` with a byte cap (~64 MB), shared
   by detail, pages, and outline.
5. **Event gateway:** coalesce `ContentDelta`/`Thinking` per connection at
   16–33 ms with a per-frame byte cap; reduce bus capacities (512–1024);
   retire the legacy global firehose (`ws.rs:74`); add a per-client byte
   budget and drop/merge deltas instead of retaining 4096 events; a lagging
   client gets a bounded tail, not a full image-bearing snapshot.
6. **Output hub:** command/tool output gets a dedicated bounded hub (live
   commands cap, finished tails cap, append cap), coalesced frames (~100 ms),
   tail replace for lagging subscribers; subscribe only while expanded.
7. **Bound aux caches:** summary cache by bytes, CLI run logs, workspace recent
   events; lower the delegation completed cache default from 512 MB to 64 MB
   and forbid `0` (unlimited); prune `spawn_locks`; release terminals and
   streaming buffers at turn end.
8. **Token sync:** concurrency 1–2, explicit full rebuild only, and a
   lightweight per-turn usage API instead of full `ConversationDetail`; make a
   schema-version bump rebuild incrementally, not all at once.
9. **Pagination/backpressure:** bounded per-client queues; paginate the
   unpaginated list query with an `updated_at` cursor; aggregate counts.
10. **Startup:** first paint must not wait on a full corpus parse; phase and
    trace startup (T3: `profile-startup.mjs`).

**Expected.** Peak Rust RSS decoupled from the largest transcript; fewer
serialized bytes; less WebView work; reconnection cheap; no multi-GB spikes
from token sync.

**Risks.** Windowed parsing must preserve `transcript_watermark` semantics,
`/clear` rollovers, rewinds, compaction, and mid-turn persisted turns; body
truncation can break diff rendering/approval history; cache invalidation by
`(mtime,size)` misses same-size rewrites; WS protocol changes must stay
compatible with remote clients. Mitigate with markers + fetch paths,
watermark tests, and snapshot/reconnect equivalence.

**Verification.** Wire RX/TX per scenario, payload budgets, reconnect
mid-stream equivalence, soak slope, cold-start profile, synthetic 1 GB
transcript peak-RSS test, token-sync peak RSS.

### WS4 — Token and context budget

**What is *not* the problem (verified).** Codeg does not replay the full
transcript on resume/import/fork: `build_resume_session_request` sends only the
session id, cwd, MCP servers and Claude meta (`connection.rs:8887-8916`),
`session/load` replay is drained and discarded (`connection.rs:11256-11330`),
and forks prefer resume precisely because load would replay history
(`connection.rs:15469`). Titles are adopted from the agent, not generated per
turn (`session_title.rs:16-19`); commit/PR text is a user-clicked one-shot
(`text_generation.rs:1-10`). The main-session prefix is mostly byte-stable: no
timestamps/date/open-file state in `connection.rs:8833-8916`, and routing
frames are appended at the end of the newest user turn.

**The real recurring spend.**

1. **Predicted next prompt — one extra model call per turn, on by default.**
   `wants_prompt_suggestions = owner_composes_prompts(...)`
   (`session_state.rs:1056,3021-3027`) is true for every ordinary composer.
   For Claude it is "one after every turn but the first, with the whole
   conversation, the main model, its adaptive thinking and every tool"
   (`registry.rs:2484-2500`), deliberately positioned to read the turn's
   prompt cache: the input is cached, but the request, output, and thinking
   are still paid every turn. For Codex it is one more title-model call per
   turn (`registry.rs:5323`); for DeepSeek it replays "the main request's
   route, effort, tools and history" (`connection.rs:990`) — effectively a
   second full turn. There is no user opt-out. The prediction is not written
   to the transcript (`registry.rs:2494-2498`), so `token_usage_turn` silently
   undercounts it. This is the highest-impact token waste.
2. **Extension hidden context — up to 32 KiB per extension per prompt, no
   aggregate cap.** `agent_mentions.rs:78`, `extensions/hooks/prompt.rs:197`;
   `prompt_admission.rs:1200` clips per extension only. Static project context
   appended on every `prompt.before` costs ~8K tokens/extension/turn.
3. **Assistant brief re-sent on every delegation resume.** Up to 20,000 chars
   (`assistant_service.rs:53`) ≈ 5K tokens, re-rendered with a fresh UUID nonce
   (`agent_mentions.rs:312`) so bytes are never reusable
   (`broker.rs:4736-4740`).
4. **No Codeg-side compaction budget for interactive sessions.** Work-task
   auto-compaction is off by default (`work_task.rs:457`,
   `work_task/engine.rs:2859-2862`); the personal agent defaults to 50 %
   (`personal_agent.rs:27`, `compaction.rs`); interactive sessions only show a
   ring (`composer-context-usage.tsx:107-125`), with no warning/button. The
   agent's own auto-compaction is the only bound.
5. **MCP schema is per session and re-sent in every request.** Full schema: 78
   tools / 58 KB compact (86.9 KB file); gating works
   (`companion.rs:729-750`): delegation ~4 KB, feedback/ask/session-info ~2.5 KB,
   browser ~5.6 KB (opt-in), computer ~10.8 KB (opt-in), personal agent 40
   tools / 31 KB. The assistant roster is appended to `delegate_to_agent`'s
   description from a live DB query (`companion.rs:859-880,970`), and the
   2-second timeout can yield two different schemas across calls
   (`companion.rs:507,873-878`).
6. **Handoff/replay material can be large.** Dispatch bundles cap at 12,000
   chars (`handoff_replay.rs:28,138-151`), but personal-agent read-along allows
   **24 MB** of attachment bytes per delivery (`handoff.rs:195`); a fresh
   (non-resumed) task retry replays the full original prompt and attachments
   (`work_task/engine.rs:8893-8970`).

**Changes, ranked.**
1. **Make prompt prediction opt-in, default off** (keep it as an explicit
   "Tab-complete next prompt"). Add global + per-agent `predict_next_prompt`;
   wire Claude to `promptSuggestions: false`, Codex/DeepSeek to their switches
   per connection (env is already per-launch). Skip prediction when the
   composer is empty/unfocused or the window is hidden. This removes one extra
   request/turn (cached input, but output/thinking still paid) for Claude, ~2×
   input for DeepSeek, and 1 title-model call/turn for Codex.
2. **Byte-stable prefix:** tier 0 static system prompt; tier 1 per-session
   stable repo rules/skills/tool schemas; tier 2 volatile (now, selection,
   tabs, notifications, nonces) only in the newest user turn. Make tool
   schemas deterministic: sort the roster, snapshot it once per launch, never
   return the timeout variant. Replace fresh UUID nonces in reusable frames
   with a content hash. Verify whether `systemPrompt` is appended on resume
   (`connection.rs:11050,15480`); send it only on `new` or key it by hash.
3. **Cap and dedupe extension hidden context:** an aggregate per-turn budget
   (e.g. 8 KiB across extensions) plus a per-session hash cache — send
   unchanged hidden text once, then deltas. Keep the 32 KiB per-extension
   guard as a backstop.
4. **Send the assistant brief once per child session**, or only when a resume
   starts a new session; reuse exact rendered bytes.
5. **Interactive compaction:** at a configurable threshold (~70 %), invoke the
   agent's advertised compact/compress command; add a "Compact now" button and
   70/90 % warnings. Never blind-truncate; pin recent turns/decisions; keep an
   opt-out.
6. **MCP schema slimming:** keep optional groups off by default (already true
   for browser/computer); shorten computer/browser descriptions; move the
   assistant roster out of the tool description; consider a minimal profile
   with one dispatcher for rarely used groups. Preserve exact schemas for
   enabled tools.
7. **Bound handoff/replay:** lower read-along from 24 MB to a few MB and use
   resource links for large files; on non-resumed retries replay a summary +
   references above a budget; keep the owner's words intact.
8. **Telemetry:** add per-conversation cache ratio
   (`cache_read / (input + cache_creation + cache_read)`) and a hidden-call
   counter for predictions (transcript facts cannot see them); add a `source`
   dimension (user turn, prediction, extension, delegation, personal agent,
   automation, one-shot) so background spend is visible. Alert when
   `cache_creation` stays high while `cache_read` is near zero after turn 1.

**Expected.** ~1 full request/turn and a title-model call removed; extension
context bounded; brief sent once; long chats bounded by compaction; token
dashboard reflects the real spend.

**Risks.** Prediction is a product feature — make it opt-in, do not delete it;
compaction can harm long tasks; deterministic schemas may delay a mid-session
roster change (refresh between turns). Mitigate with evals for long,
tool-heavy, delegation, and extension sessions, and keep every budget
opt-out-able.

**Verification.** Scripted "hi/hi/tool-heavy" turns with provider-side usage
for predictions; cache ratio per conversation; 200+ turn long chat; delegation
resume; extension prompt with static context; task retry with large
attachments.

### WS5 — Build and runtime configuration

- Release profile: evaluate thin LTO/codegen-units/strip for size and startup
  (not a RAM cure, but cheap).
- Linux: agent cgroup slices, WebKit renderer process handling, visibility
  handling parity with the existing Windows `webview_visibility.rs`.
- Static assets: Monaco/pdfjs are copied into `public/` in `postinstall`;
  audit load timing and cache headers.
- Dev/prod parity: never compare a debug build's memory against a release
  baseline.

## 5. Phases

| Phase | Duration | Deliverables | Exit criteria |
| --- | --- | --- | --- |
| **0. Instrument** | 1–2 weeks | bench scenarios, per-session attribution, wire/token/frontend probes, CI job | every target in §1 is measurable |
| **1. Quick wins** | 2–3 weeks | prediction opt-in, lazy drafts, warm-tab LRU, terminal/clock/spinner idle fixes, parser windowing/body refs, cache caps | idle ≤ 350 MiB and no idle render; 15 idle ≤ 3 GiB |
| **2. Structural** | 3–5 weeks | explicit suspend/resume + global cap, shared MCP, cgroup/containment, tiered hydration, event coalescing, turn index | 15 idle ≤ 2 GiB (≤ 3 warm); 3 stream ≤ 3 GiB; reconnect bounded |
| **3. Tokens** | 2–4 weeks | extension context budget, brief once, interactive compaction, deterministic schemas, handoff caps, hidden-call/`source` telemetry | cache_read dominant; overhead budget met; no hidden per-turn calls |
| **4. Guardrails** | ongoing | CI budgets, nightly soak, A/B harness, evals, runbook | regressions fail/warn on PRs |

## 6. Quality guardrails

The five specialized skills define the per-workstream guardrails. Programme
level:

- No feature, agent, tool, extension, locale, or setting is removed.
- No transcript/tool/approval/draft/session data is lost; full data stays
  reachable on demand.
- Interaction stays 60 fps; no layout shift; resume restores the same
  conversation, model, permissions, cwd, worktree, and tools.
- Evals: a long-session recall test, a tool-heavy test, a handoff test, and a
  resume test; compaction/truncation changes must not regress them.
- Accessibility: focus, keyboard, reduced motion, contrast, labels unchanged.
- Every change ships with before/after JSON and a CI budget.

## 7. CI and regression gates

- **Nightly/perf job** on a quiet reference runner: `idle`, `idle-15`,
  `stream-3`, `soak`, `wire`; commit JSON; PR comment with deltas.
- **Hard budgets:** idle PSS/cgroup, wakeups/engine busy, 15-session PSS,
  3-stream PSS, wire bytes per scenario, token static overhead.
- **A/B harness:** alternating runs, A/A noise floors, compare medians; no
  gate on a single run.
- **Startup profile** per release.
- **Token report** from `token_usage_turn`: per-agent prompt overhead,
  cache_read ratio, background-call share.

## 8. What T3 Code does (evidence and mapping)

T3 Code (`pingdotgg/t3code`) treats processes, buffers, payloads, renders, and
context as separately budgeted resources. The transferable practices:

| Area | T3 practice (evidence) | Codeg action |
| --- | --- | --- |
| Agent lifetime | Shared provider session; threads detach; idle unload 2 min if resumable, 30 min if not (`ProviderSessionManager.ts:97-100,2350-2380`) | Suspend/resume per session; do not multiplex in v1 (Codeg's permission/MCP/terminal/reconnect state is per connection) |
| Spawn | Worker pool, process-tree ownership, orphan sweep (`SpawnWorker.ts:16-17`, `providerProcesses.ts:74-120`) | Off-runtime spawn, process groups, orphan sweep |
| Limits | cgroup slice with CPU/IO weight and memory high/max (`agentScope.ts:31,45-50`) | Linux systemd scope per agent/worktree |
| Live buffers | 1,000 items / 8 MB; command hub 64/16/16 KB; resume replay ≤128 events/1 MB (`LiveStreamBudget.ts`, `CommandOutputHub.ts`, `ThreadStream.ts`) | Bounded per-stream buffers and replay |
| History | Page 10 turns/75 rows/1 MB; older 40/150/2 MB; detach gaps (`threadHistoryPaging.ts:26-66`) | Bounded history paging + gap contract |
| Wire | Per-scenario byte ceilings in CI (`TransferBudgetReport.integration.ts:108-139`) | Wire budgets and PR gates |
| Streaming | 50 ms coalescing, 100 ms output frames, 10 ms burst (`ThreadLiveEventCoalescer.ts`, `CommandOutputHub.ts`, `OutputProtocol.ts`) | Coalesce deltas/output before broadcast |
| UI | Streaming text separate from timeline atom; visible-only animation; `content-visibility` (`threadDetail.ts:300-430`, `visibleAnimation.ts:14-24`) | Split streaming state; pause offscreen animation |
| Background | Client leases, quiet cadence, idle compaction (`BackgroundPolicy.ts:45-55`, `IdleCompactionService.ts`) | Lease/debounce background scans and model calls |
| Tokens | Title context ≤8k chars; handoff ≤16k tokens; compact only before cache expiry (`threadTitleContext.ts`, `handoffBudget.ts`, `IdleCompaction.ts`) | Caps + cache-aware compaction |
| Telemetry | resource monitor, startup profiler, per-surface benchmarks (`native/resource-monitor`, `scripts/profile-startup.mjs`) | Equivalent Codeg instrumentation |

Reference budgets worth copying (verified in the T3 Code checkout):

- Agent cgroup: `CPUWeight=10`, `IOWeight=10`, `TasksMax=25%`,
  `MemoryHigh≈RAM−6 GiB`, `MemoryMax≈max(RAM−4 GiB, 75%)`
  (`apps/server/src/process/agentScope.ts:31,43,267`).
- Idle unload: 2 min when the agent can resume, 30 min when it cannot
  (`ProviderSessionManager.ts:97-99`).
- Live updates coalesce at 50 ms with 512 pending
  (`ThreadLiveEventCoalescer.ts:18-19`).
- History page: 75 items / 500 turn items / 1 MB; older pages 40/150/2 MB
  (`threadHistoryPaging.ts:26-66`).
- Static context: Claude system append 6.2 KB, Codex additional context 7.7 KB,
  MCP tool list JSON 64 KB (`apps/server/src/provider/agentContextBudget.json`).
- Title context ≤ 8k chars, ≤ 2k per message; handoff ≤ 16k tokens / 64k bytes;
  compact only above 100k context tokens and before cache expiry
  (`threadTitleContext.ts:10-12`, `handoffBudget.ts:12-19`,
  `IdleCompaction.ts:9-14`).
- Live animation only while intersecting, visible, and reduced-motion is off;
  `will-change` is otherwise `auto` (`visibleAnimation.ts:14-24`).

The single most important insight: explicit ceilings and eviction beat relying
on the runtime/GC. Every cache, process, buffer, page, and prompt gets a bound
and an owner.

## 9. Risks and open questions

- Which agents support true suspend/resume (`session/load`) and which need a
  warm process? Per-agent capability matrix required.
- How much of WebKit's 300 MiB remains after tiered hydration? Measure the DOM
  node count and heap before promising the 200 MiB stretch.
- What is the accepted idle-suspend latency vs memory trade-off? Product
  decision; the warm-tab LRU (default 3) and the 180 s backend sweep set the
  starting point.
- Does the token overhead differ by agent (Claude vs Codex vs OpenCode)? The
  ledger must break it down per agent/model; predictions need provider-side
  usage.
- Which installed agents can disable prompt prediction, and how? The env/meta
  switches exist per agent (`promptSuggestions`, Codex title model, DeepSeek
  replay); verify each.
- The benchmark machine is shared with the user's work; CI needs a dedicated
  quiet runner for CPU/GPU gates.

## 10. First ten PRs (two weeks)

1. **Prompt prediction opt-in, default off** (global + per-agent setting; skip
   when composer empty/unfocused/hidden). Highest token win.
2. **Lazy drafts:** do not auto-connect until first send; keep first send
   one-click.
3. **Warm-tab LRU + global cap:** keepalive touches active + N MRU + busy;
   add `CODEG_ACP_MAX_LIVE_SESSIONS`.
4. **Terminals:** initialize xterm on first open, dispose on close, blink only
   focused/visible, cap scrollback.
5. **One idle clock:** replace the 1 Hz/500 ms/1 Hz timers with a shared tick;
   stop when hidden.
6. **Pause spinners/rings on hidden tabs** and gate rail/sidebar spinners.
7. **Parser windowing + body refs:** read the JSONL tail for detail/pages;
   strip base64/tool bodies from detail/snapshot with `body_ref` and fetch on
   expansion.
8. **Event coalescing:** batch `ContentDelta`/`Thinking` at 16–33 ms; reduce
   bus capacities; remove the legacy WS firehose.
9. **Bound caches:** delegation completed cache 512 MB → 64 MB, forbid `0`;
   prune `spawn_locks`; bound summary cache and CLI logs.
10. **Measure and gate:** `idle-15`/`stream-3`/`resume` scenarios, per-session
    attribution, hidden-call counter, and a warn-only CI budget job (idle PSS,
    idle wakeups, wire bytes).

## 11. Implemented in this branch

The first, highest-leverage slice is on `perf/optimizations`; measurements are
in `docs/performance/measurements.md`.

- **Tokens:** Claude's predicted-next-prompt is **off by default**
  (`session_state.rs`); `CODEG_CLAUDE_PROMPT_SUGGESTIONS=1` opts back in. This
  removes one extra model request per user turn and the hidden per-turn call
  that `token_usage_turn` cannot see.
- **RAM (agent lifetime):** only the active tab + busy work stays warm
  (`acp-connections-context.tsx`, `constants.ts`); other tabs sleep and resume
  when shown or sent to. Even the active tab sleeps after 2 min of no user
  interaction, and the composer stays editable (`allowOfflineCompose`) so the
  next focus/send reconnects. Hidden conversation tabs are **unmounted**
  (tiered hydration), so their composer, transcript, images, Monaco models and
  terminal DOM are released.
- **Token (long sessions):** at the conversation's configured share of its
  window (default 40 %; 80k on a 200k window), 30 s after a turn goes
  idle, codeg sends the agent's own `/compact`
  (`hooks/use-idle-compaction.ts`, `constants.ts`). Claude Code's idle
  compaction does not run for the SDK entrypoint codeg drives, which is the
  main reason a long Codeg session re-sends a growing prefix while the same
  project under T3 compacts. Hidden extension context is also capped at 8 KiB
  total per prompt (`prompt_admission.rs`), and the assistant brief at 8 KiB
  of instructions per delegation resume (`agent_mentions.rs`). A new conversation (folderless chat draft or a
  folder draft) no longer spawns an agent before its first send
  (`use-connection-lifecycle.ts`, `conversation-detail-panel.tsx`); the send
  connects first and rolls back on failure. Persisted conversations still
  resume on open. Delegation completed-result cache 512 MB → 64 MB; spawn-lock map
  pruned past 4,096 entries; token-usage sync parses 2 transcripts at a time.
- **CPU/GPU:** terminal caret blinks only in the focused, visible terminal and
  only the visible terminal mounts an xterm renderer; live turn stats and
  running chips share the existing 1 Hz clock instead of owning a timer each;
  event broadcast capacities 4096 → 1024; Claude tool results are capped at
  256K chars when parsed.
- **Base process:** glibc `MALLOC_ARENA_MAX=4` + tokio
  `TOKIO_WORKER_THREADS=4` are set before the webview and children start;
  SQLite pool 5 → 3 with a 4 MiB cache; the global summary cache is bounded.
- **Live-session cap:** `CODEG_ACP_MAX_LIVE_SESSIONS` (default 6, `0` off)
  releases the oldest **idle** connections before a new spawn; a running turn,
  pending permission, background work, Remote Control or live delegation is
  never evicted.
- **Aux retention:** workspace recent events 24 → 8, CLI settled runs 200 → 64,
  events per run 10,000 → 4,000; image `data:` URLs are memoized per image
  instead of rebuilt on every render; the MCP assistant roster is sorted for a
  deterministic tools block.
- **Handoff:** personal-agent read-along 24 → 4 MiB per delivery.
- **CI:** `.github/workflows/perf.yml` runs the idle PSS/CPU/wakeup budget and
  the model-free token-overhead probe nightly on a self-hosted reference
  runner; `--fail-on-target` makes a regression fail the job.
- **Linux WebKit:** the DMA-BUF renderer is off by default
  (`CODEG_KEEP_WEBKIT_DMABUF=1` opts in). Measured WebKit 339 → 245 MiB PSS,
  GPU 188 → 0 MiB, cgroup 938 → 408 MiB. This is the single biggest idle/GPU
  win; it uses WebKit's supported non-DMA-BUF fallback.

Implemented from phases 1–4 after the first slice: tiered hydration for hidden
tabs, terminal renderer lifecycle, one shared 1 Hz idle clock, the live-session
cap, interactive idle compaction (a per-chat share of the window, default
40 %; 30 s idle with cooldown), aux retention caps,
a deterministic MCP roster, image URL memoization, and the nightly CI idle +
token budget job (`perf.yml`).

The composer now has a manual **Compact now** action in its context popover
(under the same guards as the idle compactor: owner only, a resting turn, no
live background work, an agent that offers `/compact`), a per-chat
**auto-compact share** select (30–90 %, default 40 %, stored per conversation
so a 1M window can compact at 700k instead of 80k), and the context figure
turns amber at that share and destructive at 90 %.

Still open (structural, not quick wins): a shared/HTTP MCP server to remove one
process per session, parser-level turn indexing and `body_ref` streaming,
backend delta coalescing plus per-client wire budgets, a byte-stable
extension-context cache (the 8 KiB aggregate cap is in), per-conversation
`source` telemetry for background/prediction spend, and the
`idle-15`/`stream-3` bench scenarios automated on a dedicated quiet runner.

## Appendix A — file map (starting points)

- Agent lifecycle: `src-tauri/crates/codeg-acp/src/acp/manager.rs`,
  `idle_sweep.rs`, `background_watch.rs`, `connection.rs`, `agent_process.rs`.
- Frontend connect: `src/hooks/use-connection-lifecycle.ts`,
  `src/hooks/use-connection.ts`, `src/stores/tab-store.ts`.
- MCP: `src-tauri/apps/codeg-mcp` (`tool_schema.json`, `companion.rs`).
- Frontend hot spots: `src/app/globals.css`, `src/components/message/*`,
  `src/components/extensions/*`, `src/stores/*`, `src/i18n/*`.
- Data/wire: `src-tauri/crates/codeg-core/src/web/event_bridge.rs`,
  `src-tauri/src/web/router.rs`, `src-tauri/crates/codeg-history`,
  `src-tauri/crates/codeg-core/src/db`.
- Tokens: `src-tauri/crates/codeg-acp/src/acp/prompt_hydration.rs`,
  `session_title.rs`, `text_generation.rs`,
  `src-tauri/crates/codeg-core/src/models/token_usage.rs`,
  `src-tauri/crates/codeg-personal-agent/src/personal_agent/compaction.rs`.
- Bench: `bench/perf/measure.py`, `bench/perf/README.md`,
  `bench/perf/baseline/*.json`.

## Appendix B — commands

```bash
# Frontend checks
pnpm lint . && pnpm test && pnpm build

# Rust checks (desktop). The lockfile needs rustc >= 1.94 for sea-orm/sqlx,
# and the browser feature uses `AtomicBool::try_update` (stable in 1.100); use
# the rustup stable toolchain when the system cargo is older.
cd src-tauri && RUSTUP_TOOLCHAIN=stable cargo check && \
  RUSTUP_TOOLCHAIN=stable cargo test -p codeg -p codeg-core -p codeg-acp \
    -p codeg-work -p codeg-harness -p codeg-personal-agent \
    --features codeg/test-utils

# Measure (release build on a quiet host)
python3 bench/perf/measure.py launch --binary /usr/bin/codeg --profile idle \
  --label idle --output /tmp/idle.json
python3 bench/perf/measure.py attach --profile heavy --duration 30 \
  --label heavy --output /tmp/heavy.json

# Static token/call report (no model calls)
python3 bench/perf/token_overhead.py --context-tokens 20000 --turns 100

# Opt back into Claude's predicted-next-prompt (off by default)
CODEG_CLAUDE_PROMPT_SUGGESTIONS=1 codeg
```
