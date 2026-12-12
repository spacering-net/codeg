# Codeg performance benchmark

A repeatable measurement of Codeg's RAM, CPU and GPU use on Linux, plus the
baseline recorded for the RAM/CPU/GPU optimization plan.

Targets for that plan:

| state | total PSS | CPU | rendering |
| --- | --- | --- | --- |
| idle | ≈ 300 MiB | near 0 | no continuous 60 fps |
| heavy (today ≈ 4 GiB) | ≤ 800 MiB | reasonable | — |

The tool samples a Codeg **process tree** — the Rust app, WebKitGTK's web /
network / GPU processes and their sandbox helpers, every agent stack and the
integrated terminals — so a report separates the UI cost from the agent cost.

## Quick start

```bash
# Idle: start a fresh, isolated instance, measure it, stop it.
python3 bench/perf/measure.py launch --binary /usr/bin/codeg --profile idle --label idle

# Heavy: sample the instance that is already running (never kills it).
python3 bench/perf/measure.py attach --profile heavy --duration 30 --label heavy-live

# A development build follows the same protocol.
python3 bench/perf/measure.py launch --binary src-tauri/target/debug/codeg --profile idle

# Print the JSON instead of the table, or write a named baseline.
python3 bench/perf/measure.py attach --json
python3 bench/perf/measure.py launch --binary /usr/bin/codeg \
  --profile idle --output bench/perf/baseline/idle-0.53.0-release.json
```

For a debug build, build the web frontend into the binary: a plain
`cargo build` binary points at the `devUrl` and needs the Next dev server,
whose Node process would pollute the measurement. Use
`pnpm tauri build --debug --no-bundle` (the `custom-protocol` feature) instead.
A debug build uses `codeg-dev.db` and `codeg-cli-dev`; never mix debug and
release numbers in one baseline series.

A run prints a table and writes one JSON report to
`bench/perf/results/<utc>-<label>.json` (ignored by git; use `--output` to
keep a baseline). `--no-output` skips the file and `--json` prints it.

`launch` gives the app its own `CODEG_DATA_DIR`, `XDG_*` and `TMPDIR`, so it
never reads or writes the user's sessions. It also starts a private D-Bus
session: release builds register `tauri-plugin-single-instance`, which would
otherwise forward a second launch to the running app and exit (debug builds
skip that plugin). The window is visible while it is measured — run it on an
idle desktop or a test machine.

Requirements: Linux with `/proc/<pid>/smaps_rollup` (kernel 4.14+) and
Python 3.8+ (standard library only). `dbus-run-session` is optional and used
for `launch`; `nvidia-smi` is optional and only adds ambient information.

## What the numbers mean

| metric | source | notes |
| --- | --- | --- |
| PSS | `/proc/<pid>/smaps_rollup` | Proportional Set Size: each shared page is split among its users, so the sum over the tree is the fair total. |
| RSS | `/proc/<pid>/status` | Resident Set Size. Also reported, but summing it double-counts shared library pages. |
| CPU | `/proc/<pid>/stat` (`utime`+`stime` deltas) | Percent of **one core**: 100% = one saturated core, 400% = four. The same process group can exceed 100% across threads. |
| GPU | DRM `drm-engine-render` counters in `/proc/<pid>/fdinfo` | Deduplicated per `(PCI device, DRM client id)`; duplicate fds and inherited clients are counted once. |
| GPU memory | DRM `drm-resident-system0` + `drm-resident-vram0` | Driver-reported resident GPU buffers. Shared buffers can be attributed to several clients, so across processes it is an upper bound. |
| no continuous 60 fps | compositor/Skia wakeups + render-engine busy | A 60 fps loop produces about 60 compositor wakeups/s and holds the render engine well above 5%. A blinking caret can still produce a few frames per second; the busy-tick fraction is reported for diagnosis. |

Groups in a report:

* **app** — the main Rust process.
* **webkit** — `WebKitWebProcess` (layout, paint and, on WebKitGTK 2.52,
  GPU work), `WebKitNetworkProcess`, `WebKitGPUProcess` if the engine has one,
  and the `bwrap` / `glycin` sandbox helpers.
* **ui** — `app` + `webkit`. This is the part Codeg's own code controls.
* **agents** — `node claude-agent-acp`, the agent binary itself
  (`claude`, `codex`, `opencode`, …), `codeg-mcp`, computer helpers, and
  everything they spawn.
* **terminal** — shells started by the integrated terminal.
* **other** — anything else directly under the app.
* **total** — `ui` + `agents` + `terminal` + `other`.

A `workload` row appears when `--workload-cmd` is used and is reported apart
from the Codeg tree.

## Workloads

Idle is "no workload": settle until the window has hydrated (`--settle`,
default 20 s for `launch`, 2 s for `attach`), then sample. On a fresh data
directory Codeg opens its default workspace and connects one Claude agent
idle; that agent is part of the measured idle state.

Heavy is whatever the app is doing. `attach` to a live instance during real
work is the most honest heavy sample; the report records how many agent
processes were alive. For a synthetic, repeatable heavy load, run a command
during sampling and it receives:

| variable | meaning |
| --- | --- |
| `CODEG_PERF_DATA_DIR`, `CODEG_DATA_DIR` | the measured instance's data directory |
| `CODEG_PERF_PID` | the app's root pid |
| `CODEG_PERF_URL`, `CODEG_PERF_TOKEN` | the loopback `codeg-cli` endpoint (kept out of the report) |
| `CODEG_CLI` | this build's `codeg-cli` |

```bash
# Cheap: drive the CLI API concurrently, no model calls.
--workload-cmd 'for i in $(seq 20); do "$CODEG_CLI" --data-dir "$CODEG_PERF_DATA_DIR" agents --json >/dev/null & done; wait'

# Real agent turns; small prompt, but it spends tokens.
--workload-cmd '"$CODEG_CLI" --data-dir "$CODEG_PERF_DATA_DIR" -a claude_code -p "Reply with exactly: ok" --detach'
```

Always target the measured instance explicitly with `--data-dir
"$CODEG_PERF_DATA_DIR"` (or `--url "$CODEG_PERF_URL" --token
"$CODEG_PERF_TOKEN"`). A benchmark started from inside Codeg inherits
`CODEG_CLI_ENDPOINT_FILE`, which outranks `CODEG_DATA_DIR`; the tool clears
that variable, points `CODEG_CLI_ENDPOINT_FILE` at the measured instance and
exports `CODEG_CLI`, but an explicit `--data-dir` is still the clearest.

Workload processes, and the benchmark's own shells, are excluded from the
Codeg totals.

## Targets

`--profile idle` checks, on the chosen scope (`--target-scope total` by
default):

* total PSS median ≤ 300 MiB (`--target-idle-pss`);
* total CPU median ≤ 1% of one core (`--target-idle-cpu`);
* no continuous 60 fps: compositor + Skia wakeups < 20/s
  (`--target-idle-frame-wakeups`; 60 fps is about 60/s), their CPU < 2% of
  one core (`--target-idle-frame-cpu`), and render-engine busy < 5%
  (`--target-idle-gpu`), or WebKit CPU < 2% of one core when the driver does
  not expose engine counters.

The report also shows the fraction of 1 s ticks with more than 1 ms of render
engine work. It is a diagnostic, not a pass gate: a blinking caret or a 5 fps
idle repaint trips it while a real 60 fps loop is already caught by the
wakeup and engine thresholds.

`--profile heavy` checks total PSS median ≤ 800 MiB (`--target-heavy-pss`);
CPU is informational.

`--target-scope ui` judges only `app` + `webkit`, excluding agent processes.
`--fail-on-target` exits 1 when a checked target fails, which is useful in CI
once the optimization lands.

## Baseline — 2026-12-09, Codeg 0.53.0

Machine: Linux 7.0.0-48-generic, 20 CPUs, 15.3 GiB RAM, Wayland session.
Rendering: WebKitGTK 2.52.6 on the Intel i915 iGPU (`0000:00:02.0`); the
NVIDIA RTX A2000 was idle and unused by Codeg.

Raw reports: [`baseline/idle-0.53.0-release.json`](baseline/idle-0.53.0-release.json)
and [`baseline/heavy-0.53.0-live.json`](baseline/heavy-0.53.0-live.json).

### Idle — fresh isolated release instance (25 s settle, 30 × 1 s)

Host was quiet (system CPU 6.9% median). 31 samples, 1 s.

| group | PSS MiB | RSS MiB | CPU %1c | GPU % | GPU mem MiB | procs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| app (main) | 156.3 | 311.4 | 0.97 | 0.3 | 125.2 | 1 |
| webkit (web + network) | 315.1 | 483.7 | 0.00 | 1.2 | 190.9 | 2 |
| **ui** | **471.4** | **795.1** | **0.98** | **1.5** | **316.1** | **3** |
| agents | 201.8 | 315.1 | 0.00 | 0.0 | 0.0 | 3 |
| **total** | **673.7** | **1110.6** | **1.94** | **1.5** | **316.1** | **6** |

* cgroup: **1035.9 MiB current**, 1248.6 MiB peak, 0 swap, 331.3 MiB shmem
  (GPU buffers in system RAM); `memory.stat` anon/file/shmem/kernel are in the
  JSON.
* frames: compositor 5.8 wakeups/s, Skia 1.9/s, VBlank 39.1/s, their CPU 0.00%
  of one core. Render-engine busy 1.5% median (p95 2.0%, max 2.2%); 97% of
  ticks had >1 ms of render work — a continuous **low-rate** repaint, not
  60 fps.
* CPU spread: median 1.94%, p95 3.90%, max 3.91% of one core.
* targets: PSS **FAIL** (674 > 300 MiB); CPU **FAIL** (1.94 > 1%); no
  continuous 60 fps **PASS** (7.8 wakeups/s, 1.5% engine).
* The idle agent stack (node + claude + codeg-mcp) is **201.8 MiB PSS**: a
  fresh empty workspace opens a folderless chat draft, mints a scratch
  directory and auto-connects the default agent
  (`src/contexts/tab-context.tsx`, `src/stores/tab-store.ts`,
  `src/hooks/use-connection-lifecycle.ts`). Reaching a 300 MiB *total* idle
  budget therefore also needs lazy agent connection; `--target-scope ui`
  scores only app + WebKit (471.4 MiB).

### Heavy — live instance during real work (N active agent sessions)

The live instance while the owner was working: 47 agent processes (16 Claude
Code sessions at the snapshot), 50 processes in the tree. This is an
uncontrolled but real "heavy use" sample; the workload is agent/IO-bound, not
rendering-bound.

| group | PSS MiB | RSS MiB | CPU %1c | GPU % | GPU mem MiB | procs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| app (main) | 263.7 | 304.2 | 32.68 | 1.9 | 203.5 | 1 |
| webkit (web + network) | 582.7 | 635.8 | 40.23 | 6.4 | 721.8 | 2 |
| **ui** | **844.6** | **938.0** | **74.63** | **8.5** | **924.6** | **3** |
| agents | 2234.3 | 3170.0 | 110.74 | 0.0 | 0.0 | 47 |
| **total** | **3082.9** | **4118.9** | **175.41** | **8.5** | **924.6** | **50** |

* cgroup: **7056.4 MiB current**, **8519.9 MiB peak**, 1750.2 MiB swap,
  2307.3 MiB shmem. This is the number that matches the owner's "4–8 GB"
  complaint: cgroup = PSS + page cache + kernel + the shmem that backs GPU
  buffers.
* CPU spread: median 175.4%, p95 211.3%, max 231.8% of one core (8.8% of the
  20-core machine at the median).
* frames: compositor 4.8 wakeups/s, Skia 28.1/s, VBlank 53.5/s, their CPU
  114.5% of one core.
* targets: heavy PSS **FAIL** (3083 > 800 MiB).

### Run-to-run variance

PSS is stable across idle runs: **629–674 MiB** total (UI 423–471 MiB, idle
agent 187–202 MiB). CPU and rendering are not: an earlier idle run on a
loaded host (system CPU 88.6%) measured 661.2 MiB PSS but 5.23% CPU (p95
162.7%) and 5.8% GPU. Compare CPU/GPU only on a quiet host and repeat at
least three times; the JSON records ambient system CPU so a noisy run is
identifiable.

### Not measured / unverified

* Window visibility and compositor refresh rate on Wayland (GNOME Introspect
  is denied). The window was visible and focused during these runs, but the
  tool cannot certify it; treat the idle GPU/CPU numbers as "visible window"
  measurements.
* Per-process GPU time on the NVIDIA RTX A2000: the proprietary driver exposes
  no DRM engine counters, and Codeg renders on the Intel i915 iGPU here
  (`renderD128`, pdev `0000:00:02.0`). `nvidia-smi` is recorded as ambient
  information only and shows 0% while Codeg renders.
* macOS and Windows numbers, debug-build numbers, and a synthetic
  controlled-heavy scenario (N streaming sessions with a fixed prompt) — the
  next steps should add the last one before claiming the 800 MiB heavy
  target.

## Comparing two runs

The JSON keeps every sample in `series` and the aggregate statistics in
`summary`. A quick side-by-side:

```bash
jq -r '.summary.groups | to_entries[] |
  [.key, .value.pss_mib.median, .value.rss_mib.median,
   .value.cpu_pct_one_core.median, .value.gpu_pct.median] | @tsv' run.json
```

or compare the two committed baselines:

```bash
jq -r '.summary.groups | to_entries[] |
  [.key, .value.pss_mib.median] | @tsv' \
  bench/perf/baseline/idle-0.53.0-release.json \
  bench/perf/baseline/heavy-0.53.0-live.json
```

## Measurement notes and pitfalls

* **PSS, not RSS.** In the heavy baseline the tree's RSS is several GiB while
  its PSS is smaller because agents share the same Node/Claude binaries. Both
  are reported; the targets use PSS.
* **The benchmark excludes itself.** In `attach` mode the tool often runs from
  an agent's shell inside the app; its own process subtree is removed from the
  app totals and the workload is reported separately.
* **PID reuse** is guarded by `/proc/<pid>/stat`'s `starttime`.
* **Exited processes** do not contribute their final partial CPU interval.
* **Sampling overhead** grows with the tree: a tick over 50 processes takes
  about 1.4 s here, so `samples` can be fewer than `duration / interval`.
  Rates use each tick's measured `dt`, so they stay correct.
* **WebKit process model.** On WebKitGTK 2.52 the web process also does GPU
  work; a separate `WebKitGPUProcess` is classified if a build uses one.
* **GPU counters.** Intel i915 and amdgpu expose `drm-engine-*` per client.
  NVIDIA's proprietary driver does not, so GPU time is reported as unavailable
  there and idle rendering falls back to WebKit CPU.
* **Ambient noise.** The report records system-wide CPU and load average.
  Compare runs on the same machine, with the same display state and workload;
  a busy machine shifts both numbers.
* **Window state.** A visible window can render when another app overlaps or a
  compositor animates it; minimised/occluded and headless runs are not the
  same measurement.
* **Fresh vs lived-in.** `launch` starts with an empty database and one idle
  agent; a live instance may hold many open sessions and transcripts. Compare
  like with like, or attach for the lived-in state.
