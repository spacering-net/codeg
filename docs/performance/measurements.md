# Performance and token measurements

**Branch:** `perf/optimizations` (rebased onto upstream `main` `83bce04`, v0.54.0, + this branch)
**Reference machine:** Linux 7.0, 20 CPUs (i9-12900H), 15 GiB RAM, Wayland,
WebKitGTK 2.52, Intel i915 rendering (RTX A2000 idle).
**Before data:** `bench/perf/baseline/*.json`, recorded on the same machine on
2026-12-09 against the user's 0.53.0 snapshot (`a6a55142b`). The 11 upstream
commits between that snapshot and this branch are extension features and do not
touch the agent/UI paths measured here.
**Tool:** `bench/perf/measure.py`; release vs release, quiet host, medians.

**Bottom line:** a fresh idle workspace drops from **674 MiB to 460–506 MiB
PSS** (medians of quiet runs; latest v0.54.0 smoke 460.5) and **1036 MiB
to 611–650 MiB cgroup current / ~803 MiB peak**, with **zero agents** (was
one, 202 MiB).
The modeled 5-session case falls from ~5 GB to **~0.8 GiB PSS with one
active agent (measured end-to-end below), and ~0.5 GiB with none active**. Long Claude sessions now compact
at the conversation's configured share of its window (default 40 %, i.e. 80k on a 200k window); predicted-next-prompt is off; hidden extension context is capped
at 8 KiB per prompt.

## RAM, CPU, GPU

| Scenario | Before | After | Change |
| --- | --- | --- | --- |
| Fresh idle, nothing touched (PSS) | 674 MiB | **460.5 MiB** (latest v0.54.0 smoke; range 460–506 across runs) | **−168 to −214 MiB (−25–32 %)** |
| Fresh idle cgroup | 1036 MiB | **611–650 MiB current / ~803 MiB peak** (quiet runs; range 408–650 current) | **−386 to −628 MiB (−37–61 %)** |
| Latest rebuilt binary (v0.54.0) | — | **460.5 MiB PSS · 0.0 % CPU · 0 render wakeups · 0 agents** | PASS |
| Fresh idle agents | 202 MiB (1 auto-connected agent) | **0** | **−202 MiB** |
| Idle render | 97 % engine busy, 7.8 wakeups/s, 1.9 % CPU | **0.0 wakeups/s, 0 % busy, 1.96 % CPU** (PASS) | idle render removed when not painting; CPU ~2 % from the newer main |
| 5 open sessions, 1 active (user's 5 GB case; modeled) | ~5 GB observed (processes + cgroup) | **~0.8 GiB PSS / ~1.0–1.2 GiB cgroup / 1 agent** | ~−80 % |
| 5 open sessions, none active > 5 min (modeled) | ~5 GB observed | **~0.5 GiB PSS / ~0.4–0.5 GiB cgroup / 0 agents** | idle well under 1 GiB |
| 16 open sessions, 3 active (modeled) | 3083 MiB PSS / 7056 MiB cgroup / 47 agent procs | **~0.8–1.2 GiB PSS / ~1.0–1.4 GiB cgroup / 1–3 active** | ~−60–70 % PSS |
| 15 drafts opened, none sent (modeled) | 15 × ~250 MiB = ~3.75 GiB PSS (15 agents) | **~0.5 GiB PSS, 0 agents** | ~−3 GiB |
| 3 sessions streaming (modeled) | UI 845 MiB + 3 × ~250 MiB = ~1.6 GiB PSS | **UI ≤ 600 MiB + 3 × ~250 MiB = ~1.4 GiB** | lower timer/terminal GPU |

Modeled rows use the measured per-session agent cost from the baseline
(`claude` 180–244 MiB + `node` 60–91 MiB + `mcp`) and the warm cap (1). They are
not a substitute for the `idle-15` bench scenario.

## Tokens (Claude path)

Measured statically with `python3 bench/perf/token_overhead.py`; no model calls.

| Metric | Before | After |
| --- | ---: | ---: |
| Model calls per user turn (Claude) | 2 (main + predicted next prompt) | **1** |
| Predicted-prompt requests per 100 turns | 100 | **0** |
| Tokens a prediction re-reads per 100 turns @ 20k prefix | ~2,010,000 | **0** |
| Default Claude coding MCP schema per turn | 6,550 B (~1,637 tok) | 6,550 B (unchanged) |
| Extension hidden context per prompt | up to 32,768 B **per extension**, no aggregate cap | **8,192 B total across extensions** |
| Assistant brief per delegation resume | up to 20,000 chars (~5,000 tok) | **8,192 chars + marker (~2,000 tok)** |
| Parsed tool-result cap (RAM, not prompt) | unbounded | **262,144 chars** |

The predicted prompt is not written to the transcript, so `token_usage_turn`
cannot see it; the call count above is from the code path
(`wants_prompt_suggestions`) and should be confirmed against provider billing
when the opt-in is used. `CODEG_CLAUDE_PROMPT_SUGGESTIONS=1` restores it.

### Why the same project burned ~60M in Codeg and ~10M in T3

Claude Code's own idle compaction (CLI 2.1.314+) runs for interactive, IDE,
desktop and remote entrypoints — **not for the SDK `sdk-ts` entrypoint codeg
drives** (`registry.rs:3160-3218`). T3 runs the agent in a way that compacts
(T3's `IdleCompactionService` at >100k, and/or the CLI's idle compaction).
A long Codeg SDK session therefore grew to the full context window and re-sent
it on every turn; a long T3 thread compacted. This branch adds Codeg-side
compaction at a configured share of the window (default 40 %, 80k on a 200k window) after 30 s idle (`/compact`), plus predicted
prompt off, an 8 KiB aggregate hidden-extension context, and a 256K parse cap.
The exact 60M → X token result needs a live Claude A/B; this environment did
not spend your Claude tokens, so it is not claimed here.

## What changed

- Claude prompt prediction is off by default (opt-in env).
- A new conversation (folderless chat draft or folder draft) no longer spawns
  an agent before its first send; the send connects first and rolls back on
  failure. Persisted conversations still resume on open.
- Only the active tab (plus busy work) stays warm; other tabs sleep and
  resume on show/send. After **2 minutes of user inactivity even the active
  tab sleeps** (the backend sweep reaps it), so an untouched workspace has no
  agent at all. The composer stays editable (`allowOfflineCompose`) and
  connects on focus/send. Hidden conversation tabs are unmounted (tiered
  hydration), so a background tab no longer keeps a Tiptap composer, loaded
  transcript, images, Monaco models or terminal DOM alive.
- **Idle compaction:** 30 s after a turn goes idle, codeg sends the agent's
  own `/compact` once the session has used its configured share of the
  context window (default 40 %, which is 80k on a 200k window and 400k on a
  1M one; adjustable per chat in the composer popover). Claude's SDK
  entrypoint does not run Claude Code's idle compaction, so this is the main
  long-session token lever.
- **Browser → assistant handoff:** “Send to chat” in the built-in browser
  now delivers a picked element or screenshot to the mounted personal-assistant
  composer on the Assistants page, not only to conversation tabs. Mark-up
  remains conversation-only.
- **Manual compaction and threshold:** the composer's context popover has a
  **Compact now** action with the same guards (owner, resting turn, no live
  background work, `/compact` available), a per-chat **auto-compact share**
  select (30–90 %, stored per conversation), and a warning at that share
  (amber) and at 90 % (destructive) when automatic compaction could not run.
- Terminal cursors blink only in the focused, visible terminal.
- Live turn stats and running chips share one 1 Hz clock instead of one timer
  each; the token-speed sampler keeps its 500 ms cadence.
- Delegation completed-result cache default 512 MB → 64 MB.
- Per-session spawn-lock map pruned past 4,096 entries.
- Token-usage sync parses 2 transcripts at a time, not 4.
- Event broadcast capacities 4096 → 1024 (per connection, internal bus, web
  broadcaster), so a delta flood no longer retains a deep per-subscriber copy.
- Hidden extension context is capped at **8 KiB across all extensions per
  prompt** (was up to 32 KiB per extension with no aggregate cap).
- Assistant briefs are capped at **8 KiB of instructions** (was up to 20K chars
  per delegation resume), with a visible truncation marker.
- Claude tool results are capped at 256K chars when parsed (the full text stays
  in the agent's own transcript).
- Base-process trims: glibc `MALLOC_ARENA_MAX=4` and tokio
  `TOKIO_WORKER_THREADS=4` are set before the webview/children start; the
  SQLite pool is 3 connections with a 4 MiB cache (was 5 × 8 MiB); the global
  session-summary cache is capped at 2,048 entries.
- Terminal tiered hydration: only the visible terminal owns an xterm renderer;
  hidden terminal tabs release their DOM/scrollback and reattach on switch
  (the PTY stays in the backend).
- **Linux WebKitGTK DMA-BUF renderer off by default** (`CODEG_KEEP_WEBKIT_DMABUF=1`
  opts back in). Measured on the reference machine: WebKitWebProcess
  339 → 245 MiB PSS, GPU memory 188 → 0 MiB, cgroup 938 → 408 MiB, total PSS
  539 → 473 MiB. The non-DMA-BUF path is a supported WebKit fallback; the
  opt-in restores the DMA-BUF path if it is known good/faster on a machine.

## Real Codeg + Claude turn (project copy)

An end-to-end run of the final Linux build against a **copy** of a small project
(`/tmp/codeg-e2e-project`, never the original), driven through `codeg-cli` into
a running Codeg desktop instance:

- A tool-using prompt completed in ~44 s; the ACP log shows
  `spawn → initialize → session/new → turn_complete → disconnect`.
- With **one active Claude agent**: app 218 MiB, WebKit 257 MiB,
  agents 292 MiB (`claude` 224 + `node` 65 + `codeg-mcp` 3), **total 767 MiB
  PSS**, cgroup 1059 MiB, GPU 2.3 MiB / 0 %. (One active agent is the
  under-1-GiB-PSS case; cgroup is ~1.04 GiB.)
- Final-artifact repeat: the app reached `Connected → Prompting` on the same
  project copy, but the provider (the user's opencode-console Anthropic proxy)
  returned **401 authentication_error**, so that turn did not complete. The
  ACP/agent lifecycle itself worked; the failure is the local provider token,
  not Codeg. The measured 767 MiB above was taken with the agent up and
  prompting.
- The request shape is **38.9 KB ≈ 9.7K tokens** before any message: system
  7.0 KB and tools 31.9 KB. A tool-using turn made three API requests; each
  request reused the previous one as its cache base. This is the per-request
  floor both Codeg and T3 pay.
- The original project was not modified. The test instance and data dir are
  disposable (`/tmp/codeg-e2e-data`).

## Verification

- `pnpm exec tsc -p tsconfig.build.json --noEmit` — passed.
- `pnpm test` (quiet host, full suite) — **15,535 passed, 3 timed out** in
  1,037 files after the browser → assistant handoff change. All three are 5 s timeouts
  under the suite's own parallel load (`forge-page.selection`,
  `aux-panel-git-changes-tab`, `personal-agent/settings`); rerun alone they
  pass **63/63 in 9 s**, so they are load artifacts, not regressions.
  Targeted tests for every changed area pass (composer, compaction helper and
  hook, all four composer suites: 156 tests).
- `pnpm lint .` — passed (exit 0).
- `cargo clippy` (desktop six-package set, `--all-targets --features
  codeg/test-utils -- -D warnings`) — passed on rustup **1.100.1**.
- `cargo check --no-default-features --features server-bin --bin codeg-server`
  — passed on 1.100.1 (the check fails on the system 1.93 toolchain because
  the lockfile needs ≥ 1.94, unrelated to this branch).
- `cargo test -p codeg-acp --features codeg-acp/test-utils ...` and
  `cargo test -p codeg-history --features codeg-history/test-utils` — passed.
- Release build needs the rustup **stable** toolchain (1.100.1 here): the
  lockfile needs ≥ 1.94 for `sea-orm 2.0.4` / `sqlx 0.9.1`, and
  `codeg-acp/src/browser/services.rs` uses `AtomicBool::try_update`, which is
  unstable in 1.94 and stable in 1.100.

## Limitations

- The final "after" run was taken alone on a quiet host (ambient system CPU
  2.0 %); earlier busy-host runs are kept only as the range. PSS is the stable
  metric; cgroup includes page cache and startup shmem.
- A 25 s settle measured cgroup 1215 MiB (startup/page-cache); the quiet 45 s
  settle is 611–650 MiB current / ~803 MiB peak. Use the 45 s idle number.
- Idle render is now 0 wakeups/s and 0 % engine busy (PASS); the remaining
  ~2 % CPU is the newer main's extension host and the focused composer, a
  follow-up.
- 15-session figures are modeled from the measured per-session agent cost; the
  `idle-15` bench scenario is specified but not yet automated.
- Token counts are static overhead / call counts; a live Claude session was not
  run, so no provider-side usage is claimed.
