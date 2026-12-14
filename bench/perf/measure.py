#!/usr/bin/env python3
"""Measure codeg's RAM, CPU and GPU use on Linux.

The tool samples a codeg process *tree* (the desktop app, WebKitGTK's web /
network / GPU processes and every agent stack it spawned) and writes one JSON
report plus a human-readable table. It is meant to be run before and after a
performance change, on the same machine, with the same workload, so the two
reports compare.

Two ways to get a tree:

  launch   start a fresh instance with its own data directory and XDG
           directories, wait for it to settle, sample it, then stop it.
  attach   sample an instance that is already running (never kills it).

Linux only: memory comes from /proc/<pid>/smaps_rollup (PSS), CPU from
/proc/<pid>/stat, and GPU busy time from the DRM render-engine counters in
/proc/<pid>/fdinfo (i915/amdgpu expose them; NVIDIA's proprietary driver does
not, in which case GPU time is unavailable and the report says so).

See bench/perf/README.md for the methodology, the targets and the baseline
numbers recorded on 2026-12-09.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

SCHEMA = "codeg-perf/1"
CLK_TCK = os.sysconf("SC_CLK_TCK")
SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]

# Groups a process class belongs to. "ui" is derived from app + webkit.
CLASS_GROUP = {
    "app": "app",
    "web": "webkit",
    "net": "webkit",
    "gpu": "webkit",
    "webkit-helper": "webkit",
    "agent": "agents",
    "mcp": "agents",
    "helper": "agents",
    "terminal": "terminal",
    "other": "other",
}
GROUP_ORDER = ["app", "webkit", "ui", "agents", "terminal", "other", "total"]

AGENT_COMMS = {
    "claude",
    "codex",
    "opencode",
    "gemini",
    "qwen",
    "aider",
    "goose",
    "crush",
    "cursor-agent",
    "cline",
    "openclaw",
    "copilot",
    "amp",
    "droid",
    "kimi",
    "iflow",
    "qoder",
    "trae",
    "swe-agent",
    "openhands",
}
AGENT_CMDLINE_HINTS = (
    "claude-agent-acp",
    "claude-agent-sdk",
    "@anthropic-ai/claude",
    "codex-acp",
    "opencode acp",
    "gemini --acp",
    "goose acp",
    "cursor-agent",
)
MCP_COMMS = {"codeg-mcp"}
HELPER_COMMS = {"codeg-computer-helper", "cua-driver"}
SHELL_COMMS = {"bash", "zsh", "fish", "sh", "dash", "ksh", "tcsh", "nu", "elvish", "xonsh"}
# comm is truncated to 15 characters by the kernel ("WebKitWebProces"), so
# these prefixes stay inside that limit.
WEBKIT_PREFIXES = (
    ("webkitwebproce", "web"),
    ("webkitnetworkp", "net"),
    ("webkitgpuproce", "gpu"),
)


# --------------------------------------------------------------------------
# /proc readers
# --------------------------------------------------------------------------

def read_text(path: str) -> str | None:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            return f.read()
    except (OSError, IOError):
        return None


def read_bytes(path: str) -> bytes | None:
    try:
        with open(path, "rb") as f:
            return f.read()
    except (OSError, IOError):
        return None


def read_stat(pid: int) -> dict | None:
    raw = read_text(f"/proc/{pid}/stat")
    if not raw:
        return None
    lp = raw.find("(")
    rp = raw.rfind(")")
    if lp < 0 or rp < 0:
        return None
    comm = raw[lp + 1 : rp]
    rest = raw[rp + 2 :].split()
    if len(rest) < 22:
        return None
    try:
        return {
            "pid": pid,
            "comm": comm,
            "state": rest[0],
            "ppid": int(rest[1]),
            "pgrp": int(rest[2]),
            "utime": int(rest[11]),
            "stime": int(rest[12]),
            "threads": int(rest[17]),
            "starttime": int(rest[19]),
            "vsize": int(rest[20]),
            "rss_pages": int(rest[21]),
        }
    except (ValueError, IndexError):
        return None


def read_all_stats() -> dict[int, dict]:
    stats: dict[int, dict] = {}
    try:
        names = os.listdir("/proc")
    except OSError:
        return stats
    for name in names:
        if not name.isdigit():
            continue
        st = read_stat(int(name))
        if st is not None:
            stats[st["pid"]] = st
    return stats


def read_cmdline(pid: int) -> str:
    raw = read_bytes(f"/proc/{pid}/cmdline")
    if not raw:
        return ""
    return raw.replace(b"\0", b" ").decode("utf-8", errors="replace").strip()


def read_environ(pid: int) -> dict[str, str]:
    raw = read_bytes(f"/proc/{pid}/environ")
    out: dict[str, str] = {}
    if not raw:
        return out
    for item in raw.split(b"\0"):
        key, sep, value = item.partition(b"=")
        if sep:
            out[key.decode("utf-8", errors="replace")] = value.decode(
                "utf-8", errors="replace"
            )
    return out


def _kib(line: str) -> int:
    try:
        return int(line.split()[1])
    except (ValueError, IndexError):
        return 0


def read_mem(pid: int) -> dict:
    """PSS/RSS/swap in KiB. PSS is the fair share of shared pages."""
    mem = {
        "pss_kib": 0,
        "pss_anon_kib": 0,
        "pss_file_kib": 0,
        "pss_shmem_kib": 0,
        "rss_kib": 0,
        "swap_kib": 0,
        "swap_pss_kib": 0,
        "uss_kib": 0,
        "pss_source": "smaps_rollup",
    }
    rollup = read_text(f"/proc/{pid}/smaps_rollup")
    private_clean = private_dirty = 0
    if rollup:
        for line in rollup.splitlines():
            if line.startswith("Pss:"):
                mem["pss_kib"] = _kib(line)
            elif line.startswith("Pss_Anon:"):
                mem["pss_anon_kib"] = _kib(line)
            elif line.startswith("Pss_File:"):
                mem["pss_file_kib"] = _kib(line)
            elif line.startswith("Pss_Shmem:"):
                mem["pss_shmem_kib"] = _kib(line)
            elif line.startswith("Swap:"):
                mem["swap_kib"] = _kib(line)
            elif line.startswith("SwapPss:"):
                mem["swap_pss_kib"] = _kib(line)
            elif line.startswith("Private_Clean:"):
                private_clean = _kib(line)
            elif line.startswith("Private_Dirty:"):
                private_dirty = _kib(line)
        mem["uss_kib"] = private_clean + private_dirty
    status = read_text(f"/proc/{pid}/status")
    if status:
        for line in status.splitlines():
            if line.startswith("VmRSS:"):
                mem["rss_kib"] = _kib(line)
                break
    if not mem["pss_kib"]:
        # smaps_rollup can be unavailable in some sandboxes; RSS is the
        # fallback, but mark it so a report never silently treats it as PSS.
        mem["pss_kib"] = mem["rss_kib"]
        mem["pss_source"] = "rss_fallback"
    return mem


def parse_drm_kib(value: str) -> int:
    """Parse a DRM usage-stat size to KiB.

    The kernel writes bytes by default but drivers may append ``KiB``/``MiB``
    (e.g. ``drm-shared-system0: 80 MiB`` next to ``drm-total-system0: 1632628
    KiB``), so the suffix cannot be ignored.
    """
    parts = value.split()
    if not parts:
        return 0
    try:
        number = float(parts[0])
    except ValueError:
        return 0
    unit = parts[1].lower() if len(parts) > 1 else "b"
    factor = {
        "b": 1.0 / 1024.0,
        "kib": 1.0,
        "mib": 1024.0,
        "gib": 1024.0 * 1024.0,
        "tib": 1024.0 * 1024.0 * 1024.0,
    }.get(unit, 1.0 / 1024.0)
    return int(number * factor)


def read_exe(pid: int) -> str:
    try:
        return os.path.basename(os.readlink(f"/proc/{pid}/exe"))
    except OSError:
        return ""


def read_gpu_clients(pid: int) -> dict[tuple[str, str], dict]:
    """DRM clients held by ``pid``, keyed by (pci device, client id).

    Every fd of the same client reports the same engine counters, so duplicate
    fds are folded by taking the maximum. A process can hold several clients
    (several opens of /dev/dri/renderD*); those are summed by the caller.
    """
    clients: dict[tuple[str, str], dict] = {}
    fdinfo_dir = f"/proc/{pid}/fdinfo"
    try:
        fds = os.listdir(fdinfo_dir)
    except OSError:
        return clients
    for fd in fds:
        text = read_text(os.path.join(fdinfo_dir, fd))
        if not text or "drm-driver:" not in text:
            continue
        fields: dict[str, str] = {}
        for line in text.splitlines():
            key, _, value = line.partition(":")
            if key.startswith("drm-"):
                fields[key.strip()] = value.strip()
        pdev = fields.get("drm-pdev", "?")
        client_id = fields.get("drm-client-id", f"fd{fd}")
        key = (pdev, client_id)
        cur = clients.get(key)
        if cur is None:
            cur = {
                "driver": fields.get("drm-driver", "?"),
                "pdev": pdev,
                "client_id": client_id,
                "render_ns": 0,
                "copy_ns": 0,
                "video_ns": 0,
                "resident_system_kib": 0,
                "resident_vram_kib": 0,
                "shared_system_kib": 0,
                "shared_vram_kib": 0,
                "has_render": False,
            }
            clients[key] = cur
        if "drm-engine-render" in fields:
            cur["has_render"] = True
        for name, field in (
            ("render_ns", "drm-engine-render"),
            ("copy_ns", "drm-engine-copy"),
            ("video_ns", "drm-engine-video"),
        ):
            value = fields.get(field)
            if value:
                try:
                    cur[name] = max(cur[name], int(value.split()[0]))
                except (ValueError, IndexError):
                    pass
        for name, field in (
            ("resident_system_kib", "drm-resident-system0"),
            ("resident_vram_kib", "drm-resident-vram0"),
            ("shared_system_kib", "drm-shared-system0"),
            ("shared_vram_kib", "drm-shared-vram0"),
        ):
            value = fields.get(field)
            if value:
                cur[name] = max(cur[name], parse_drm_kib(value))
    return clients


FRAME_KINDS = ("compositor", "skia", "vblank")


def read_frame_threads(pid: int) -> dict[str, dict]:
    """Frame-production threads of one process.

    ``drm-engine-render`` says how expensive frames are, not how often they are
    produced: a cheap 60 fps loop can sit under 2% engine busy. WebKitGTK names
    its frame threads ``ThreadedCompositor`` (truncated to ``eadedCompositor``
    in comm), ``SkiaGPUWorker`` and, in the UI process, ``VBlankMonitor``.
    Voluntary context switches are the wakeups that produce or present frames.
    """
    result = {
        kind: {"cpu_ticks": 0, "wakeups": 0, "threads": 0}
        for kind in FRAME_KINDS
    }
    task_dir = f"/proc/{pid}/task"
    try:
        tids = os.listdir(task_dir)
    except OSError:
        return result
    for tid in tids:
        comm = (read_text(f"{task_dir}/{tid}/comm") or "").strip().lower()
        if "compositor" in comm:
            kind = "compositor"
        elif "skiagpuworker" in comm:
            kind = "skia"
        elif "vblankmonitor" in comm:
            kind = "vblank"
        else:
            continue
        st = read_stat(int(tid))
        if st is None:
            continue
        wakeups = 0
        status = read_text(f"{task_dir}/{tid}/status") or ""
        for line in status.splitlines():
            if line.startswith("voluntary_ctxt_switches:"):
                try:
                    wakeups = int(line.split()[1])
                except (ValueError, IndexError):
                    pass
                break
        result[kind]["cpu_ticks"] += st["utime"] + st["stime"]
        result[kind]["wakeups"] += wakeups
        result[kind]["threads"] += 1
    return result


def read_cgroup_path(pid: int) -> str | None:
    text = read_text(f"/proc/{pid}/cgroup") or ""
    for line in text.splitlines():
        if line.startswith("0::"):
            return line[3:].strip()
    # cgroup v1 fallback: the line whose controller list names memory.
    for line in text.splitlines():
        parts = line.split(":")
        if len(parts) == 3 and "memory" in parts[1].split(","):
            return parts[2].strip()
    return None


class Cgroup:
    """The app's cgroup (v2) memory accounting.

    This is the number the user sees in a system monitor: it includes mapped
    PSS, page cache, kernel slab and the shmem that backs GPU buffers, so it is
    larger than a PSS sum and is tracked beside it, never added to it.
    """

    def __init__(self, pid: int):
        self.path = read_cgroup_path(pid)
        self.dir: Path | None = None
        if self.path:
            candidate = Path("/sys/fs/cgroup") / self.path.lstrip("/")
            if (candidate / "memory.current").is_file():
                self.dir = candidate

    @property
    def available(self) -> bool:
        return self.dir is not None

    @staticmethod
    def _mib(raw: str | None) -> float | None:
        try:
            return int(raw) / (1024.0 * 1024.0)
        except (TypeError, ValueError):
            return None

    def read_current(self) -> dict | None:
        if not self.dir:
            return None
        return {
            "current_mib": self._mib(read_text(str(self.dir / "memory.current"))),
            "swap_mib": self._mib(read_text(str(self.dir / "memory.swap.current"))),
        }

    def read_peak(self) -> float | None:
        if not self.dir:
            return None
        return self._mib(read_text(str(self.dir / "memory.peak")))

    def read_stat(self) -> dict:
        if not self.dir:
            return {}
        out: dict[str, float] = {}
        text = read_text(str(self.dir / "memory.stat")) or ""
        for line in text.splitlines():
            key, _, value = line.partition(" ")
            if key in ("anon", "file", "shmem", "kernel", "slab", "sock"):
                mib = self._mib(value.strip())
                if mib is not None:
                    out[key] = round(mib, 2)
        return out

    def read_cpu_usec(self) -> int | None:
        """Cumulative CPU time of the cgroup, including exited processes."""
        if not self.dir:
            return None
        text = read_text(str(self.dir / "cpu.stat")) or ""
        for line in text.splitlines():
            if line.startswith("usage_usec "):
                try:
                    return int(line.split()[1])
                except (ValueError, IndexError):
                    return None
        return None

    def read_pressure(self) -> dict:
        """PSI avg10 for memory and CPU, as recorded at the end of the run."""
        out: dict[str, float] = {}
        if not self.dir:
            return out
        for resource in ("cpu", "memory", "io"):
            text = read_text(str(self.dir / f"{resource}.pressure")) or ""
            for line in text.splitlines():
                if line.startswith("some "):
                    for part in line.split()[1:]:
                        if part.startswith("avg10="):
                            try:
                                out[f"{resource}_some_avg10"] = float(
                                    part.split("=", 1)[1]
                                )
                            except ValueError:
                                pass
                    break
        return out


def count_cgroup_members(path: str | None) -> int:
    if not path:
        return 0
    count = 0
    for name in os.listdir("/proc"):
        if name.isdigit() and read_cgroup_path(int(name)) == path:
            count += 1
    return count


def read_system_cpu() -> tuple[int, int]:
    """(busy, total) jiffies from /proc/stat's aggregate cpu line."""
    text = read_text("/proc/stat")
    if not text:
        return 0, 0
    for line in text.splitlines():
        if line.startswith("cpu "):
            parts = [int(x) for x in line.split()[1:]]
            if len(parts) < 4:
                return 0, 0
            user, nice, system, idle = parts[0], parts[1], parts[2], parts[3]
            iowait = parts[4] if len(parts) > 4 else 0
            irq = parts[5] if len(parts) > 5 else 0
            softirq = parts[6] if len(parts) > 6 else 0
            steal = parts[7] if len(parts) > 7 else 0
            total = user + nice + system + idle + iowait + irq + softirq + steal
            busy = total - idle - iowait
            return busy, total
    return 0, 0


# --------------------------------------------------------------------------
# Tree and classification
# --------------------------------------------------------------------------

def tree_pids(root: int, stats: dict[int, dict]) -> set[int]:
    children: dict[int, list[int]] = {}
    for pid, st in stats.items():
        children.setdefault(st["ppid"], []).append(pid)
    out: set[int] = set()
    stack = [root]
    while stack:
        pid = stack.pop()
        if pid in out or pid not in stats:
            continue
        out.add(pid)
        stack.extend(children.get(pid, ()))
    return out


def is_descendant(pid: int, ancestor: int, stats: dict[int, dict]) -> bool:
    seen = set()
    while pid in stats and pid not in seen:
        if pid == ancestor:
            return True
        seen.add(pid)
        pid = stats[pid]["ppid"]
    return False


def _basename(cmdline: str) -> str:
    if not cmdline:
        return ""
    first = cmdline.split(" ", 1)[0]
    return os.path.basename(first)


def explicit_class(pid: int, root: int, st: dict, cmdline: str) -> str | None:
    if pid == root:
        return "app"
    comm = st["comm"]
    lower = comm.lower()
    exe = read_exe(pid).lower()
    for prefix, klass in WEBKIT_PREFIXES:
        if lower.startswith(prefix) or exe.startswith(prefix):
            return klass
    if lower in MCP_COMMS or exe in MCP_COMMS:
        return "mcp"
    if lower in HELPER_COMMS or exe in HELPER_COMMS:
        return "helper"
    if lower in AGENT_COMMS or exe in AGENT_COMMS:
        return "agent"
    joined = cmdline.lower()
    if any(hint in joined for hint in AGENT_CMDLINE_HINTS):
        return "agent"
    base = _basename(cmdline).lower()
    if base in MCP_COMMS:
        return "mcp"
    if base in HELPER_COMMS:
        return "helper"
    if base.startswith("codeg-mcp") or base.startswith("codeg-computer-helper"):
        return "mcp" if base.startswith("codeg-mcp") else "helper"
    return None


def classify_tree(
    root: int,
    stats: dict[int, dict],
    cmdlines: dict[int, str],
) -> dict[int, str]:
    """Assign a class to every pid in the tree.

    Unknown binaries inherit the class of their parent, so sandbox helpers
    under WebKit count as WebKit and a build tool spawned by an agent counts
    as agent work.
    """
    classes: dict[int, str] = {}
    children: dict[int, list[int]] = {}
    for pid, st in stats.items():
        children.setdefault(st["ppid"], []).append(pid)

    order: list[int] = []
    stack = [root]
    while stack:
        pid = stack.pop(0)
        if pid in classes or pid not in stats:
            continue
        classes[pid] = None  # type: ignore[assignment]
        order.append(pid)
        stack.extend(children.get(pid, ()))

    for pid in order:
        st = stats[pid]
        klass = explicit_class(pid, root, st, cmdlines.get(pid, ""))
        if klass is None:
            parent = stats[pid]["ppid"]
            inherited = classes.get(parent)
            if inherited in ("web", "net", "gpu", "webkit-helper"):
                klass = "webkit-helper"
            elif inherited in ("agent", "mcp", "helper"):
                klass = "agent"
            elif inherited == "terminal":
                klass = "terminal"
            elif inherited == "app":
                # A shell started by the app (the integrated terminal) is
                # terminal work; anything else directly under the app is
                # "other". A shell started by an agent stays agent work above.
                klass = "terminal" if st["comm"] in SHELL_COMMS else "other"
            else:
                klass = inherited or "other"
        classes[pid] = klass

    # WebKitGTK's bwrap sandbox is the *parent* of the web process, not its
    # child, so it looked like a direct child of the app. Anything whose
    # subtree contains a WebKit process is a WebKit helper.
    for pid in reversed(order):
        if pid == root or classes.get(pid) != "other":
            continue
        child_classes = {classes.get(c) for c in children.get(pid, ())}
        if child_classes & {"web", "net", "gpu", "webkit-helper"}:
            classes[pid] = "webkit-helper"

    classes.pop(root, None)
    classes[root] = "app"
    return classes


def group_of(klass: str) -> str:
    return CLASS_GROUP.get(klass, "other")


# --------------------------------------------------------------------------
# Sampling
# --------------------------------------------------------------------------

def _stats(values: list[float]) -> dict | None:
    if not values:
        return None
    ordered = sorted(values)
    n = len(ordered)
    p95 = ordered[max(0, min(n - 1, int(round(0.95 * (n - 1)))))]
    return {
        "median": round(statistics.median(ordered), 3),
        "mean": round(statistics.fmean(ordered), 3),
        "min": round(ordered[0], 3),
        "max": round(ordered[-1], 3),
        "p95": round(p95, 3),
    }


class Sampler:
    def __init__(self, root: int, self_pid: int, workload_pid: int | None):
        self.root = root
        self.self_pid = self_pid
        self.workload_pid = workload_pid
        self.prev: dict[int, dict] = {}
        self.prev_clients: dict[tuple[str, str], dict] = {}
        self.prev_t: float | None = None
        self.prev_sys: tuple[int, int] | None = None
        self.prev_frame: dict[int, dict] = {}
        self.group_series: dict[str, dict[str, list[float]]] = {}
        self.proc_series: dict[tuple[int, int], dict] = {}
        self.device_series: dict[tuple[str, str], dict[str, list[float]]] = {}
        self.frame_series: dict[str, list[float]] = {
            f"{kind}_{metric}": []
            for kind in FRAME_KINDS
            for metric in ("wakeups_s", "cpu_pct")
        }
        self.frame_available = False
        self.cgroup = Cgroup(root)
        self.cgroup_series: dict[str, list[float]] = {
            "current_mib": [],
            "swap_mib": [],
        }
        self.render_busy: list[bool] = []
        self.tick_reports: list[dict] = []
        self.gpu_available = False
        self.cgroup_cpu_start = self.cgroup.read_cpu_usec()
        self.observer_in_tree = False
        self.observer_pss_mib = 0.0
        self.pss_fallback = False
        stats = read_all_stats()
        if self.self_pid in stats:
            walk = stats[self.self_pid]["ppid"]
            seen: set[int] = set()
            while walk in stats and walk != root and walk not in seen:
                seen.add(walk)
                self.observer_pss_mib += read_mem(walk)["pss_kib"] / 1024.0
                walk = stats[walk]["ppid"]
            self.observer_in_tree = walk == root

    def _series(self, group: str) -> dict[str, list[float]]:
        if group not in self.group_series:
            self.group_series[group] = {
                "pss_kib": [],
                "rss_kib": [],
                "swap_kib": [],
                "cpu_pct": [],
                "gpu_pct": [],
                "gpu_mem_kib": [],
                "count": [],
            }
        return self.group_series[group]

    def _proc(self, pid: int, starttime: int, comm: str, klass: str) -> dict:
        key = (pid, starttime)
        if key not in self.proc_series:
            self.proc_series[key] = {
                "pid": pid,
                "comm": comm,
                "class": klass,
                "pss_kib": [],
                "rss_kib": [],
                "cpu_pct": [],
                "gpu_pct": [],
                "gpu_mem_kib": [],
                "seen": 0,
            }
        return self.proc_series[key]

    def tick(self) -> dict:
        t = time.monotonic()
        stats = read_all_stats()
        if self.root not in stats:
            raise SystemExit(f"codeg root process {self.root} is gone")

        app_tree = tree_pids(self.root, stats)
        workload_tree: set[int] = set()
        if self.workload_pid and self.workload_pid in stats:
            workload_tree = tree_pids(self.workload_pid, stats)
        self_tree = (
            tree_pids(self.self_pid, stats) if self.self_pid in stats else set()
        )
        if self.self_pid in app_tree:
            # attach: the benchmark itself runs inside the app's tree (from an
            # agent's shell), so its own subtree is measurement overhead. The
            # workload stays out of that subtraction so it can be reported.
            exclude = self_tree - workload_tree
        else:
            # launch: the app is a child of the benchmark. Exclude only the
            # launcher processes that are not the app or its workload.
            exclude = self_tree - app_tree - workload_tree
        tree = app_tree - exclude
        workload_set = workload_tree - exclude
        tree -= workload_set

        cmdlines = {pid: read_cmdline(pid) for pid in tree | workload_set}
        classes = classify_tree(self.root, stats, cmdlines)

        procs: dict[int, dict] = {}
        for pid in tree:
            st = stats[pid]
            mem = read_mem(pid)
            procs[pid] = {
                "pid": pid,
                "ppid": st["ppid"],
                "starttime": st["starttime"],
                "comm": st["comm"],
                "class": classes.get(pid, "other"),
                "threads": st["threads"],
                "cpu_ticks": st["utime"] + st["stime"],
                "gpu": read_gpu_clients(pid),
                **mem,
            }

        # Workload is reported separately, through the same numbers.
        workload_procs: dict[int, dict] = {}
        for pid in workload_set:
            st = stats[pid]
            workload_procs[pid] = {
                "pid": pid,
                "ppid": st["ppid"],
                "starttime": st["starttime"],
                "comm": st["comm"],
                "class": "workload",
                "threads": st["threads"],
                "cpu_ticks": st["utime"] + st["stime"],
                "gpu": read_gpu_clients(pid),
                **read_mem(pid),
            }

        # DRM clients are per file: several processes can inherit the same
        # client (fork), and duplicate fds repeat its counters. Deduplicate by
        # (pci device, client id) across the whole tree.
        client_owner: dict[tuple[str, str], dict] = {}
        for bucket in (procs, workload_procs):
            for pid, p in bucket.items():
                for key, client in p["gpu"].items():
                    prev_owner = client_owner.get(key)
                    if prev_owner is None or client["render_ns"] > prev_owner["client"]["render_ns"]:
                        client_owner[key] = {"pid": pid, "client": client, "bucket": bucket}

        dt = None if self.prev_t is None else max(1e-6, t - self.prev_t)

        gpu_delta: dict[tuple[str, str], int] = {}
        for key, owner in client_owner.items():
            prev = self.prev_clients.get(key)
            if prev is not None:
                gpu_delta[key] = max(0, owner["client"]["render_ns"] - prev["render_ns"])
            else:
                gpu_delta[key] = 0
        self.prev_clients = {
            key: {"render_ns": owner["client"]["render_ns"]}
            for key, owner in client_owner.items()
        }
        if any(
            owner["client"].get("has_render")
            for owner in client_owner.values()
        ):
            self.gpu_available = True

        sys_now = read_system_cpu()
        system_cpu_pct = None
        if self.prev_sys is not None and self.prev_t is not None:
            busy0, total0 = self.prev_sys
            busy1, total1 = sys_now
            if total1 > total0:
                system_cpu_pct = round(
                    100.0 * (busy1 - busy0) / (total1 - total0), 2
                )
        self.prev_sys = sys_now
        self.prev_t = t

        # Frame-production threads: WebKit's compositor and Skia GPU workers,
        # plus the UI process's VBlank monitor. Engine-busy measures cost, not
        # frame rate, so these wakeups are what tell an idle frame loop from an
        # idle app. Only app/web/GPU processes have them.
        frame_tick = {
            f"{kind}_{metric}": 0.0
            for kind in FRAME_KINDS
            for metric in ("wakeups_s", "cpu_pct")
        }
        for pid, p in procs.items():
            if p["class"] not in ("app", "web", "gpu"):
                continue
            threads = read_frame_threads(pid)
            if any(threads[kind]["threads"] for kind in FRAME_KINDS):
                self.frame_available = True
            prev = self.prev_frame.get(pid)
            if prev and prev["starttime"] == p["starttime"] and dt:
                for kind in FRAME_KINDS:
                    now = threads[kind]
                    before = prev["kinds"][kind]
                    wakeups = max(0, now["wakeups"] - before["wakeups"])
                    ticks = max(0, now["cpu_ticks"] - before["cpu_ticks"])
                    frame_tick[f"{kind}_wakeups_s"] += wakeups / dt
                    frame_tick[f"{kind}_cpu_pct"] += 100.0 * ticks / CLK_TCK / dt
            self.prev_frame[pid] = {
                "starttime": p["starttime"],
                "kinds": threads,
            }
        if dt is not None:
            # The first tick has no delta; including its zeros would bias the
            # CPU/GPU/frame medians downward.
            for key, value in frame_tick.items():
                self.frame_series[key].append(value)

        cgroup_now = self.cgroup.read_current()
        if cgroup_now and cgroup_now.get("current_mib") is not None:
            self.cgroup_series["current_mib"].append(cgroup_now["current_mib"])
            if cgroup_now.get("swap_mib") is not None:
                self.cgroup_series["swap_mib"].append(cgroup_now["swap_mib"])

        # Per-process instantaneous values.
        proc_cpu: dict[int, float | None] = {}
        proc_gpu: dict[int, float] = {}
        for pid, p in procs.items():
            prev = self.prev.get(pid)
            if prev is not None and prev["starttime"] == p["starttime"] and dt:
                ticks = p["cpu_ticks"] - prev["cpu_ticks"]
                proc_cpu[pid] = 100.0 * ticks / CLK_TCK / dt
            else:
                proc_cpu[pid] = None
            proc_gpu[pid] = 0.0
        for key, delta in gpu_delta.items():
            owner = client_owner[key]["pid"]
            if owner in proc_gpu and dt:
                proc_gpu[owner] += 100.0 * delta / (dt * 1e9)

        # GPU memory per process, from its unique clients.
        proc_gpu_mem: dict[int, int] = {pid: 0 for pid in procs}
        for key, owner in client_owner.items():
            pid = owner["pid"]
            if pid in proc_gpu_mem:
                c = owner["client"]
                proc_gpu_mem[pid] += c["resident_system_kib"] + c["resident_vram_kib"]

        # Device series: sum the unique clients on each device once per tick,
        # so a device's number is the tree's total on that GPU, not one entry
        # per client.
        device_render: dict[tuple[str, str], float] = {}
        device_resident: dict[tuple[str, str], float] = {}
        for key, owner in client_owner.items():
            c = owner["client"]
            dev = (c["pdev"], c["driver"])
            device_render.setdefault(dev, 0.0)
            device_resident.setdefault(dev, 0.0)
            if dt:
                device_render[dev] += 100.0 * gpu_delta[key] / (dt * 1e9)
            device_resident[dev] += (
                c["resident_system_kib"] + c["resident_vram_kib"]
            ) / 1024.0
        for dev in device_render:
            if dev not in self.device_series:
                self.device_series[dev] = {"render_pct": [], "resident_mib": []}
            if dt is not None:
                self.device_series[dev]["render_pct"].append(device_render[dev])
                self.device_series[dev]["resident_mib"].append(device_resident[dev])
        if dt is not None:
            # A 1 ms render burst in a 1 s tick is 0.1%. A continuous 60 fps
            # loop keeps this fraction near 1; idle keeps it near 0.
            self.render_busy.append(
                any(value > 0.1 for value in device_render.values())
            )

        # Aggregate per group.
        agg: dict[str, dict[str, float]] = {
            name: {
                "pss_kib": 0.0,
                "rss_kib": 0.0,
                "swap_kib": 0.0,
                "cpu_pct": 0.0,
                "gpu_pct": 0.0,
                "gpu_mem_kib": 0.0,
                "count": 0.0,
            }
            for name in ("app", "webkit", "agents", "terminal", "other", "workload")
        }
        for pid, p in procs.items():
            if p["pss_source"] != "smaps_rollup":
                self.pss_fallback = True
            group = group_of(p["class"])
            agg[group]["pss_kib"] += p["pss_kib"]
            agg[group]["rss_kib"] += p["rss_kib"]
            agg[group]["swap_kib"] += p["swap_pss_kib"]
            agg[group]["gpu_mem_kib"] += proc_gpu_mem.get(pid, 0)
            agg[group]["count"] += 1
            if proc_cpu[pid] is not None:
                agg[group]["cpu_pct"] += proc_cpu[pid]
            agg[group]["gpu_pct"] += proc_gpu.get(pid, 0.0)
            series = self._proc(pid, p["starttime"], p["comm"], p["class"])
            series["pss_kib"].append(p["pss_kib"] / 1024.0)
            series["rss_kib"].append(p["rss_kib"] / 1024.0)
            series["gpu_mem_kib"].append(proc_gpu_mem.get(pid, 0) / 1024.0)
            if proc_cpu[pid] is not None:
                series["cpu_pct"].append(proc_cpu[pid])
            if dt is not None:
                series["gpu_pct"].append(proc_gpu.get(pid, 0.0))
            series["seen"] += 1

        for pid, p in workload_procs.items():
            prev = self.prev.get(pid)
            if prev is not None and prev["starttime"] == p["starttime"] and dt:
                ticks = p["cpu_ticks"] - prev["cpu_ticks"]
                cpu = 100.0 * ticks / CLK_TCK / dt
            else:
                cpu = 0.0
            agg["workload"]["pss_kib"] += p["pss_kib"]
            agg["workload"]["rss_kib"] += p["rss_kib"]
            agg["workload"]["swap_kib"] += p["swap_pss_kib"]
            agg["workload"]["cpu_pct"] += cpu
            agg["workload"]["count"] += 1

        # ui = app + webkit; total = ui + agents + terminal + other (+ workload
        # is reported apart from the app).
        ui = {k: agg["app"][k] + agg["webkit"][k] for k in agg["app"]}
        total = {
            k: ui[k] + agg["agents"][k] + agg["terminal"][k] + agg["other"][k]
            for k in ui
        }
        agg["ui"] = ui
        agg["total"] = total

        series_names = ["app", "webkit", "ui", "agents", "terminal", "other", "total"]
        if workload_procs:
            series_names.append("workload")
        for name in series_names:
            s = self._series(name)
            for metric in ("pss_kib", "rss_kib", "swap_kib", "gpu_mem_kib"):
                s[metric].append(agg[name][metric])
            s["count"].append(agg[name]["count"])
            if dt is not None:
                # No delta on the first tick; don't bias the medians with 0.
                s["cpu_pct"].append(agg[name]["cpu_pct"])
                s["gpu_pct"].append(agg[name]["gpu_pct"])

        self.prev = {
            pid: {
                "starttime": p["starttime"],
                "cpu_ticks": p["cpu_ticks"],
            }
            for pid, p in {**procs, **workload_procs}.items()
        }

        report = {
            "t": round(t, 3),
            "dt": None if dt is None else round(dt, 3),
            "system_cpu_pct": system_cpu_pct,
            "frame": {key: round(value, 2) for key, value in frame_tick.items()},
            "cgroup": (
                {
                    "current_mib": round(cgroup_now["current_mib"], 1),
                    "swap_mib": (
                        round(cgroup_now["swap_mib"], 1)
                        if cgroup_now.get("swap_mib") is not None
                        else None
                    ),
                }
                if cgroup_now and cgroup_now.get("current_mib") is not None
                else None
            ),
            "groups": {},
        }
        for name in ("app", "webkit", "ui", "agents", "terminal", "other", "total", "workload"):
            a = agg[name]
            report["groups"][name] = {
                "pss_mib": round(a["pss_kib"] / 1024.0, 2),
                "rss_mib": round(a["rss_kib"] / 1024.0, 2),
                "swap_mib": round(a["swap_kib"] / 1024.0, 2),
                "cpu_pct_one_core": round(a["cpu_pct"], 2),
                "gpu_pct": round(a["gpu_pct"], 2),
                "gpu_mem_mib": round(a["gpu_mem_kib"] / 1024.0, 2),
                "processes": int(a["count"]),
            }
        self.tick_reports.append(report)
        return report

    def summary(self) -> dict:
        groups: dict[str, dict] = {}
        for name, s in self.group_series.items():
            groups[name] = {
                "pss_mib": _stats([v / 1024.0 for v in s["pss_kib"]]),
                "rss_mib": _stats([v / 1024.0 for v in s["rss_kib"]]),
                "swap_mib": _stats([v / 1024.0 for v in s["swap_kib"]]),
                "cpu_pct_one_core": _stats(s["cpu_pct"]),
                "gpu_pct": _stats(s["gpu_pct"]),
                "gpu_mem_mib": _stats([v / 1024.0 for v in s["gpu_mem_kib"]]),
                "processes_median": _stats(s["count"])["median"] if s["count"] else 0,
            }

        processes = []
        for (pid, _start), s in self.proc_series.items():
            processes.append(
                {
                    "pid": pid,
                    "comm": s["comm"],
                    "class": s["class"],
                    "pss_mib_median": _stats(s["pss_kib"])["median"],
                    "rss_mib_median": _stats(s["rss_kib"])["median"],
                    "cpu_pct_median": (
                        _stats(s["cpu_pct"])["median"] if s["cpu_pct"] else None
                    ),
                    "gpu_pct_median": (
                        _stats(s["gpu_pct"])["median"] if s["gpu_pct"] else None
                    ),
                    "gpu_mem_mib_median": _stats(s["gpu_mem_kib"])["median"],
                    "samples_seen": s["seen"],
                }
            )
        processes.sort(key=lambda p: (-p["pss_mib_median"], p["pid"]))

        devices = []
        for (pdev, driver), s in self.device_series.items():
            devices.append(
                {
                    "pdev": pdev,
                    "driver": driver,
                    "render_pct": _stats(s["render_pct"]),
                    "resident_mib": _stats(s["resident_mib"]),
                }
            )

        return {
            "groups": groups,
            "processes": processes,
            "devices": devices,
            "frame": {
                key: _stats(values) for key, values in self.frame_series.items()
            },
            "frame_available": self.frame_available,
            "cgroup": {
                "path": self.cgroup.path,
                "available": self.cgroup.available,
                "shared_with_benchmark": self.cgroup.path
                == read_cgroup_path(os.getpid()),
                "current_mib": _stats(self.cgroup_series["current_mib"]),
                "swap_mib": _stats(self.cgroup_series["swap_mib"]),
                "peak_mib": self.cgroup.read_peak(),
                "stat_mib": self.cgroup.read_stat(),
                "cpu_usage_s": (
                    round(
                        (self.cgroup.read_cpu_usec() - self.cgroup_cpu_start)
                        / 1_000_000.0,
                        3,
                    )
                    if self.cgroup_cpu_start is not None
                    and self.cgroup.read_cpu_usec() is not None
                    else None
                ),
                "pressure": self.cgroup.read_pressure(),
            },
            "observer": {
                "in_tree": self.observer_in_tree,
                "ancestor_pss_mib": round(self.observer_pss_mib, 1),
            },
            "gpu_busy_fraction": (
                round(sum(self.render_busy) / len(self.render_busy), 3)
                if self.render_busy
                else None
            ),
            "pss_fallback": self.pss_fallback,
            "gpu_available": self.gpu_available,
            "samples": len(self.tick_reports),
            "warnings": self._warnings(),
        }

    def _warnings(self) -> list[str]:
        warnings: list[str] = []
        if self.pss_fallback:
            warnings.append(
                "smaps_rollup unavailable for some processes; RSS was used as PSS"
            )
        if self.observer_in_tree:
            warnings.append(
                "the benchmark runs inside the app tree; about "
                f"{self.observer_pss_mib:.0f} MiB of the measuring agent stack "
                "is included in the totals"
            )
        if self.cgroup.available and self.cgroup.path == read_cgroup_path(os.getpid()):
            warnings.append(
                "the benchmark shares the app's cgroup; its own memory is "
                "included in cgroup numbers"
            )
        swap = _stats(self.cgroup_series["swap_mib"])
        if swap and swap["median"] > 256:
            warnings.append(
                f"the app is swapping ({swap['median']:.0f} MiB median); "
                "PSS understates its real footprint"
            )
        if not self.gpu_available:
            warnings.append(
                "no DRM render-engine counters; GPU time is unmeasured"
            )
        return warnings


# --------------------------------------------------------------------------
# Environment and app metadata
# --------------------------------------------------------------------------

def run_cmd(cmd: list[str]) -> str | None:
    try:
        out = subprocess.run(
            cmd, capture_output=True, text=True, timeout=5, check=False
        )
        if out.returncode != 0:
            return None
        return out.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return None


def read_meminfo() -> dict[str, int]:
    out: dict[str, int] = {}
    text = read_text("/proc/meminfo") or ""
    for line in text.splitlines():
        key, _, rest = line.partition(":")
        if rest:
            try:
                out[key.strip()] = int(rest.split()[0])
            except (ValueError, IndexError):
                pass
    return out


def webkit_version() -> str | None:
    out = run_cmd(
        ["dpkg-query", "-W", "-f=${Version}", "libwebkit2gtk-4.1-0"]
    )
    return out or None


def nvidia_smi() -> dict | None:
    if not shutil.which("nvidia-smi"):
        return None
    out = run_cmd(
        [
            "nvidia-smi",
            "--query-gpu=name,utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ]
    )
    if not out:
        return None
    gpus = []
    for line in out.splitlines():
        parts = [p.strip() for p in line.split(",")]
        if len(parts) >= 4:
            gpus.append(
                {
                    "name": parts[0],
                    "utilization_pct": parts[1],
                    "memory_used_mib": parts[2],
                    "memory_total_mib": parts[3],
                }
            )
    return {"gpus": gpus} if gpus else None


def git_metadata() -> dict:
    if not (REPO_ROOT / ".git").exists():
        return {}
    commit = run_cmd(["git", "-C", str(REPO_ROOT), "rev-parse", "--short", "HEAD"])
    status = run_cmd(["git", "-C", str(REPO_ROOT), "status", "--porcelain"])
    return {
        "commit": commit,
        "dirty": bool(status),
    }


def endpoint_for(pid: int, environ: dict[str, str]) -> dict | None:
    data_dir = environ.get("CODEG_DATA_DIR")
    candidates: list[Path] = []
    if data_dir:
        candidates.append(Path(data_dir))
    xdg_data = environ.get("XDG_DATA_HOME") or str(Path.home() / ".local" / "share")
    candidates.append(Path(xdg_data) / "app.codeg")
    candidates.append(Path.home() / ".local" / "share" / "app.codeg")
    candidates.append(Path.home() / ".codeg")
    seen = set()
    for candidate in candidates:
        if candidate in seen:
            continue
        seen.add(candidate)
        path = candidate / "cli" / f"endpoint-{pid}.json"
        raw = read_text(str(path))
        if not raw:
            continue
        try:
            data = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if data.get("pid") == pid:
            return data
    return None


def display_path(path: str | None) -> str | None:
    """Hide the user's home directory from reports committed to the repo."""
    if not path:
        return path
    home = str(Path.home())
    if path == home:
        return "~"
    if path.startswith(home + os.sep):
        return "~" + path[len(home):]
    return path


def environment_metadata(root: int) -> dict:
    environ = read_environ(root)
    endpoint = endpoint_for(root, environ) or {}
    exe = None
    try:
        exe = os.readlink(f"/proc/{root}/exe")
    except OSError:
        pass
    meminfo = read_meminfo()
    cgroup = Cgroup(root)
    return {
        "kernel": os.uname().release,
        "machine": os.uname().machine,
        "cpus": os.cpu_count(),
        "mem_total_mib": round(meminfo.get("MemTotal", 0) / 1024.0, 1),
        "loadavg_start": os.getloadavg(),
        "display": {
            "session_type": environ.get("XDG_SESSION_TYPE"),
            "display": environ.get("DISPLAY"),
            "wayland_display": environ.get("WAYLAND_DISPLAY"),
        },
        "webkit_version": webkit_version(),
        "nvidia_smi": nvidia_smi(),
        "git": git_metadata(),
        "cgroup": {
            "path": cgroup.path,
            "available": cgroup.available,
            "members": count_cgroup_members(cgroup.path),
            "same_as_benchmark": cgroup.path == read_cgroup_path(os.getpid()),
        },
        "app": {
            "pid": root,
            "binary": display_path(exe),
            "data_dir": display_path(
                endpoint.get("data_dir") or environ.get("CODEG_DATA_DIR")
            ),
            "version": endpoint.get("version"),
            "build": endpoint.get("build"),
            "runtime": endpoint.get("runtime"),
            "started_at": endpoint.get("started_at"),
        },
        "endpoint": {
            "url": endpoint.get("url"),
        },
    }


# --------------------------------------------------------------------------
# Launch / attach
# --------------------------------------------------------------------------

def log_tail(path: Path, lines: int = 40) -> str:
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""
    return "\n".join(text.splitlines()[-lines:])


def wait_for_root(
    launcher_pid: int, data_dir: Path, timeout: float
) -> tuple[int, dict]:
    expected = f"CODEG_DATA_DIR={data_dir}"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        stats = read_all_stats()
        for pid, st in stats.items():
            if not st["comm"].startswith("codeg"):
                continue
            if st["comm"] == "codeg-server":
                continue
            environ = read_environ(pid)
            if environ.get("CODEG_DATA_DIR") != str(data_dir):
                continue
            # The data directory is the identity. A transient systemd scope
            # may reparent the app, so ancestry is not required.
            # Wait until the page has a web process: the window is up.
            tree = tree_pids(pid, stats)
            classes = classify_tree(
                pid, stats, {p: read_cmdline(p) for p in tree}
            )
            if any(classes.get(p) in ("web", "net", "gpu") for p in tree):
                return pid, environment_metadata(pid)
        time.sleep(0.25)
    raise SystemExit(f"the launched app did not appear within {timeout:.0f}s")


def terminate_launch(
    proc: subprocess.Popen, root: int, data_dir: Path, unit: str | None = None
) -> None:
    """Stop only the instance this tool started."""
    # The process group covers dbus-run-session and the app.
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        pass
    try:
        proc.wait(timeout=8)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
    # Agents may have left the group; stop the tree we measured, but only
    # processes that still carry our data directory (PID-reuse guard).
    stats = read_all_stats()
    if root in stats:
        for pid in sorted(tree_pids(root, stats), reverse=True):
            if read_environ(pid).get("CODEG_DATA_DIR") != str(data_dir):
                continue
            try:
                os.kill(pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
    if unit:
        # Remove the transient scope even if something survived the tree kill.
        subprocess.run(
            ["systemctl", "--user", "stop", f"{unit}.scope"],
            capture_output=True,
            timeout=10,
            check=False,
        )


def launch(
    args: argparse.Namespace,
) -> tuple[int, subprocess.Popen, Path, dict, bool, str | None]:
    binary = Path(args.binary).expanduser().resolve()
    if not binary.exists():
        raise SystemExit(f"binary not found: {binary}")
    isolated = not args.no_isolate
    if args.data_dir:
        data_dir = Path(args.data_dir).expanduser().resolve()
        data_dir.mkdir(parents=True, exist_ok=True)
        temporary = False
    else:
        data_dir = Path(tempfile.mkdtemp(prefix="codeg-perf-"))
        temporary = True

    base_env = os.environ.copy()
    env = base_env.copy()
    # CODEG_HOME outranks CODEG_DATA_DIR for several roots; never inherit it
    # from the session that launched the benchmark unless --env sets it.
    env.pop("CODEG_HOME", None)
    env["CODEG_DATA_DIR"] = str(data_dir)
    if isolated:
        for key in ("xdg", "share", "cache", "config", "tmp"):
            path = data_dir / f".{key}"
            path.mkdir(parents=True, exist_ok=True)
        env["XDG_RUNTIME_DIR"] = str(data_dir / ".xdg")
        env["XDG_DATA_HOME"] = str(data_dir / ".share")
        env["XDG_CACHE_HOME"] = str(data_dir / ".cache")
        env["XDG_CONFIG_HOME"] = str(data_dir / ".config")
        env["TMPDIR"] = str(data_dir / ".tmp")
    for item in args.env:
        key, sep, value = item.partition("=")
        if not sep:
            raise SystemExit(f"--env expects KEY=VALUE, got {item!r}")
        env[key] = value

    cmd = [str(binary), *args.arg]
    if not args.no_private_bus:
        # A private session bus lets a second release build start even though
        # tauri-plugin-single-instance already owns the real bus's name. With
        # the real bus a release launch would signal the running app, forward
        # argv (including a deep link) into the owner's session and exit, so
        # refuse rather than silently measure the wrong instance.
        if not shutil.which("dbus-run-session"):
            raise SystemExit(
                "dbus-run-session is required to launch a release build safely; "
                "install dbus or pass --no-private-bus for a debug build "
                "(debug builds skip single-instance)"
            )
        cmd = ["dbus-run-session", "--", *cmd]

    # A transient systemd scope gives the app its own cgroup, so
    # memory.current/peak/stat describe this instance alone instead of the
    # desktop session that launched the benchmark.
    unit = None
    popen_env = env
    if not args.no_isolate_cgroup and shutil.which("systemd-run"):
        probe = subprocess.run(
            ["systemd-run", "--user", "--scope", "--collect", "--quiet", "--", "true"],
            capture_output=True,
            timeout=20,
            check=False,
        )
        if probe.returncode == 0:
            unit = f"codeg-perf-{os.getpid()}-{int(time.time())}"
            # systemd-run itself must reach the user manager through the real
            # XDG_RUNTIME_DIR, while the app needs the isolated one. /usr/bin/env
            # applies the isolated variables to the app only.
            overrides = [
                f"{key}={value}"
                for key, value in env.items()
                if base_env.get(key) != value
            ]
            cmd = [
                "systemd-run",
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--unit",
                unit,
                "--",
                "/usr/bin/env",
                *overrides,
                *cmd,
            ]
            popen_env = base_env
        else:
            print(
                "systemd-run cannot create a scope; cgroup numbers will be "
                "shared with the desktop session",
                file=sys.stderr,
            )

    log_path = data_dir / "app.log"
    log_file = open(log_path, "wb")
    proc = subprocess.Popen(
        cmd,
        env=popen_env,
        stdout=log_file,
        stderr=subprocess.STDOUT,
        stdin=subprocess.DEVNULL,
        start_new_session=True,
    )
    try:
        root, meta = wait_for_root(proc.pid, data_dir, args.launch_timeout)
    except BaseException:
        if proc.poll() is None:
            terminate_launch(proc, proc.pid, data_dir, unit)
        tail = log_tail(log_path)
        if tail:
            print(tail, file=sys.stderr)
        if temporary and not args.keep_data:
            shutil.rmtree(data_dir, ignore_errors=True)
        raise
    return root, proc, data_dir, meta, temporary, unit


def attach(
    args: argparse.Namespace,
) -> tuple[int, None, Path | None, dict, bool, None]:
    stats = read_all_stats()
    if args.pid:
        if args.pid not in stats:
            raise SystemExit(f"no such process: {args.pid}")
        root = args.pid
        st = stats[root]
        if args.name and not st["comm"].startswith(args.name):
            raise SystemExit(
                f"pid {root} is {st['comm']!r}, not {args.name!r}"
            )
    else:
        wanted = args.name or "codeg"
        found = []
        for pid, st in stats.items():
            if not st["comm"].startswith(wanted):
                continue
            if st["comm"] in ("codeg-server", "codeg-mcp", "codeg-cli"):
                continue
            base = os.path.basename(read_cmdline(pid).split(" ", 1)[0])
            if base in ("codeg-mcp", "codeg-server", "codeg-cli", "codeg-computer-helper"):
                continue
            found.append(pid)
        if not found:
            raise SystemExit(
                f"no running {wanted!r} desktop process found; use --pid"
            )
        if len(found) > 1:
            lines = [f"  {pid}  {read_cmdline(pid)[:100]}" for pid in found]
            raise SystemExit(
                "several candidate processes; pick one with --pid:\n" + "\n".join(lines)
            )
        root = found[0]
    meta = environment_metadata(root)
    data_dir = meta["app"].get("data_dir")
    return root, None, Path(data_dir) if data_dir else None, meta, False, None


# --------------------------------------------------------------------------
# Targets
# --------------------------------------------------------------------------

def evaluate_targets(
    args: argparse.Namespace, summary: dict, sampler: Sampler
) -> dict:
    targets: dict[str, dict] = {}
    scope = args.target_scope
    group = summary["groups"].get(scope) or summary["groups"].get("total", {})
    pss = group.get("pss_mib") or {}
    cpu = group.get("cpu_pct_one_core") or {}
    gpu = group.get("gpu_pct") or {}
    webkit = summary["groups"].get("webkit", {})
    webkit_cpu = (webkit.get("cpu_pct_one_core") or {}).get("median")

    if args.profile == "idle":
        targets[f"idle_{scope}_pss_mib"] = {
            "target": args.target_idle_pss,
            "value": pss.get("median"),
            "unit": f"MiB PSS (median, {scope})",
            "pass": pss.get("median") is not None
            and pss["median"] <= args.target_idle_pss,
        }
        targets[f"idle_{scope}_cpu_pct_one_core"] = {
            "target": args.target_idle_cpu,
            "value": cpu.get("median"),
            "unit": f"% of one core (median, {scope})",
            "pass": cpu.get("median") is not None
            and cpu["median"] <= args.target_idle_cpu,
        }
        frame_wakeups = None
        frame_cpu = None
        if summary.get("frame_available"):
            frame = summary.get("frame", {})
            frame_wakeups = (
                ((frame.get("compositor_wakeups_s") or {}).get("median") or 0.0)
                + ((frame.get("skia_wakeups_s") or {}).get("median") or 0.0)
            )
            frame_cpu = (
                ((frame.get("compositor_cpu_pct") or {}).get("median") or 0.0)
                + ((frame.get("skia_cpu_pct") or {}).get("median") or 0.0)
            )
        busy_fraction = summary.get("gpu_busy_fraction")
        render_ok = True
        if sampler.gpu_available:
            # Busy-tick fraction is reported as a diagnostic. A 1 ms repaint
            # in a 1 s tick trips it, so it is not a pass gate on its own;
            # engine busy and frame wakeups distinguish a 60 fps loop from a
            # blinking caret.
            render_ok = (
                gpu.get("median") is not None
                and gpu["median"] < args.target_idle_gpu
            )
        if frame_wakeups is not None:
            # A cheap 60 fps loop can stay under the render-engine threshold,
            # so frame production is checked as well as cost.
            passed = (
                frame_wakeups < args.target_idle_frame_wakeups
                and frame_cpu < args.target_idle_frame_cpu
                and render_ok
            )
            busy_text = (
                f", busy {busy_fraction:.0%}"
                if busy_fraction is not None
                else ""
            )
            targets["no_continuous_rendering"] = {
                "target": (
                    f"< {args.target_idle_frame_wakeups} compositor+Skia wakeups/s, "
                    f"< {args.target_idle_frame_cpu} %1c, "
                    f"render < {args.target_idle_gpu}%"
                ),
                "value": (
                    f"{frame_wakeups:.2f} w/s, {frame_cpu:.2f} %1c{busy_text}"
                ),
                "unit": "frame threads (median) + render engine",
                "pass": passed,
            }
        elif sampler.gpu_available:
            targets["no_continuous_rendering"] = {
                "target": (
                    f"< {args.target_idle_gpu} % render-engine busy, "
                    f"< {args.target_idle_busy_fraction:.0%} busy ticks"
                ),
                "value": gpu.get("median"),
                "unit": f"% GPU render engine (median, {scope})",
                "pass": render_ok,
            }
        else:
            targets["no_continuous_rendering"] = {
                "target": f"< {args.target_idle_webkit_cpu} % of one core in WebKit",
                "value": webkit_cpu,
                "unit": "% of one core (GPU counters unavailable)",
                "pass": webkit_cpu is not None
                and webkit_cpu < args.target_idle_webkit_cpu,
            }
    elif args.profile == "heavy":
        targets[f"heavy_{scope}_pss_mib"] = {
            "target": args.target_heavy_pss,
            "value": pss.get("median"),
            "unit": f"MiB PSS (median, {scope})",
            "pass": pss.get("median") is not None
            and pss["median"] <= args.target_heavy_pss,
        }
        targets[f"heavy_{scope}_cpu_pct_one_core"] = {
            "target": None,
            "value": cpu.get("median"),
            "unit": f"% of one core (median, {scope}, informational)",
            "pass": None,
        }
    return targets


# --------------------------------------------------------------------------
# Output
# --------------------------------------------------------------------------

def fmt(value, digits: int = 1) -> str:
    if value is None:
        return "-"
    return f"{value:.{digits}f}"


def print_report(
    args: argparse.Namespace,
    meta: dict,
    summary: dict,
    targets: dict,
    sampler: Sampler,
    output_path: Path | None,
) -> None:
    env = meta
    app = env.get("app", {})
    print()
    print(f"codeg perf — {args.label or 'run'}")
    print(f"host        {env['kernel']} {env['machine']} · {env['cpus']} CPUs · "
          f"{env['mem_total_mib']:.1f} MiB RAM · "
          f"{env['display'].get('session_type') or '?'}")
    print(f"app         {app.get('binary') or '?'} · {app.get('version') or '?'} · "
          f"{app.get('build') or '?'} · pid {app.get('pid')}")
    print(f"data dir    {app.get('data_dir') or '?'}")
    print(f"sampling    {summary['samples']} samples · {args.interval:.2f}s · "
          f"settle {args.settle:.0f}s · workload {args.workload_cmd or 'none'}")
    sys_cpu = _stats(
        [r["system_cpu_pct"] for r in sampler.tick_reports
         if r.get("system_cpu_pct") is not None]
    )
    if sys_cpu:
        print(f"system CPU  {sys_cpu['median']:.1f}% of machine (ambient, median)")
    print()

    header = (
        f"{'group':<10} {'PSS MiB':>9} {'RSS MiB':>9} {'CPU %1c':>9} "
        f"{'GPU %':>7} {'GPU MiB':>9} {'procs':>6}"
    )
    print(header)
    print("-" * len(header))
    for name in GROUP_ORDER:
        g = summary["groups"].get(name)
        if not g:
            continue
        pss = (g["pss_mib"] or {}).get("median")
        rss = (g["rss_mib"] or {}).get("median")
        cpu = (g["cpu_pct_one_core"] or {}).get("median")
        gpu = (g["gpu_pct"] or {}).get("median")
        gmem = (g["gpu_mem_mib"] or {}).get("median")
        print(
            f"{name:<10} {fmt(pss):>9} {fmt(rss):>9} {fmt(cpu, 2):>9} "
            f"{fmt(gpu, 1):>7} {fmt(gmem):>9} {int(g.get('processes_median') or 0):>6}"
        )
    if "workload" in summary["groups"]:
        g = summary["groups"]["workload"]
        print(
            f"{'workload':<10} {fmt((g['pss_mib'] or {}).get('median')):>9} "
            f"{fmt((g['rss_mib'] or {}).get('median')):>9} "
            f"{fmt((g['cpu_pct_one_core'] or {}).get('median'), 2):>9} "
            f"{'':>7} {'':>9} {int(g.get('processes_median') or 0):>6}"
        )

    total = summary["groups"].get("total") or {}
    cpu_stats = total.get("cpu_pct_one_core") or {}
    gpu_stats = total.get("gpu_pct") or {}
    pss_stats = total.get("pss_mib") or {}
    print()
    print(
        f"total CPU   median {fmt(cpu_stats.get('median'), 2)} · "
        f"p95 {fmt(cpu_stats.get('p95'), 2)} · "
        f"max {fmt(cpu_stats.get('max'), 2)} % of one core"
    )
    print(
        f"total GPU   median {fmt(gpu_stats.get('median'))} · "
        f"p95 {fmt(gpu_stats.get('p95'))} · "
        f"max {fmt(gpu_stats.get('max'))} % render engine"
    )
    print(
        f"total PSS   median {fmt(pss_stats.get('median'))} · "
        f"p95 {fmt(pss_stats.get('p95'))} · "
        f"max {fmt(pss_stats.get('max'))} MiB"
    )

    print()
    print("top processes by PSS")
    print(f"  {'pid':>7}  {'class':<13} {'comm':<18} {'PSS MiB':>8} "
          f"{'CPU %1c':>8} {'GPU %':>7} {'seen':>5}")
    for p in summary["processes"][: args.top]:
        print(
            f"  {p['pid']:>7}  {p['class']:<13} {p['comm'][:18]:<18} "
            f"{fmt(p['pss_mib_median']):>8} {fmt(p['cpu_pct_median'], 2):>8} "
            f"{fmt(p['gpu_pct_median']):>7} {p['samples_seen']:>5}"
        )

    if summary.get("devices"):
        print()
        print("GPU devices")
        for dev in summary["devices"]:
            r = (dev["render_pct"] or {}).get("median")
            res = (dev["resident_mib"] or {}).get("median")
            print(f"  {dev['driver']} {dev['pdev']}: render {fmt(r)}% · "
                  f"resident {fmt(res)} MiB")
    else:
        print()
        print("GPU devices   none exposed through DRM fdinfo")

    cgroup = summary.get("cgroup") or {}
    if cgroup.get("available"):
        cur = (cgroup.get("current_mib") or {}).get("median")
        peak = cgroup.get("peak_mib")
        swap = (cgroup.get("swap_mib") or {}).get("median")
        stat = cgroup.get("stat_mib") or {}
        extra = ""
        if stat.get("shmem") is not None:
            extra = f" · shmem {fmt(stat.get('shmem'))} MiB"
        print(
            f"cgroup      {fmt(cur)} MiB current · {fmt(peak)} MiB peak · "
            f"{fmt(swap)} MiB swap{extra}"
        )
    if summary.get("frame_available"):
        frame = summary.get("frame") or {}
        comp = (frame.get("compositor_wakeups_s") or {}).get("median")
        skia = (frame.get("skia_wakeups_s") or {}).get("median")
        vblank = (frame.get("vblank_wakeups_s") or {}).get("median")
        comp_cpu = (frame.get("compositor_cpu_pct") or {}).get("median") or 0.0
        skia_cpu = (frame.get("skia_cpu_pct") or {}).get("median") or 0.0
        print(
            f"frames      compositor {fmt(comp, 1)} w/s · Skia {fmt(skia, 1)} w/s · "
            f"VBlank {fmt(vblank, 1)} w/s · CPU {fmt(comp_cpu + skia_cpu, 2)} %1c"
        )

    if targets:
        print()
        print(f"targets ({args.profile})")
        for key, t in targets.items():
            raw = t["value"]
            value = fmt(raw) if isinstance(raw, (int, float)) else str(raw or "-")
            verdict = "-"
            if t["pass"] is True:
                verdict = "PASS"
            elif t["pass"] is False:
                verdict = "FAIL"
            print(f"  {key:<32} {value:>9}  {t['target'] or 'info'}  {verdict}")

    if output_path:
        print()
        print(f"json        {output_path}")


def write_output(args: argparse.Namespace, payload: dict) -> Path | None:
    if args.no_output:
        return None
    if args.output:
        path = Path(args.output).expanduser()
        if not path.is_absolute():
            path = (Path.cwd() / path).resolve()
    else:
        stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        label = "".join(
            c if c.isalnum() or c in "-_." else "-" for c in (args.label or "run")
        )
        path = SCRIPT_DIR / "results" / f"{stamp}-{label}.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    return path


# --------------------------------------------------------------------------
# Main
# --------------------------------------------------------------------------

def build_parser() -> argparse.ArgumentParser:
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--duration", type=float, default=30.0,
                        help="seconds to sample (default: 30)")
    common.add_argument("--interval", type=float, default=1.0,
                        help="seconds between samples (default: 1)")
    common.add_argument("--settle", type=float, default=None,
                        help="seconds to wait before sampling (default: 20 launch, 2 attach)")
    common.add_argument("--workload-cmd", default=None,
                        help="shell command to run during sampling; sees CODEG_PERF_* env")
    common.add_argument("--workload-cwd", default=str(REPO_ROOT),
                        help="working directory for --workload-cmd")
    common.add_argument("--profile", choices=["none", "idle", "heavy"], default="none",
                        help="which success targets to evaluate (default: none)")
    common.add_argument("--target-scope", choices=["total", "ui"], default="total",
                        help="apply targets to the whole tree or only app+WebKit (default: total)")
    common.add_argument("--label", default=None, help="name for the report")
    common.add_argument("--output", default=None,
                        help="JSON path (default: bench/perf/results/<utc>-<label>.json)")
    common.add_argument("--no-output", action="store_true", help="print only, write no JSON")
    common.add_argument("--json", action="store_true", help="print the JSON, not the table")
    common.add_argument("--top", type=int, default=20,
                        help="process rows to print (default: 20)")
    common.add_argument("--fail-on-target", action="store_true",
                        help="exit 1 when any target fails")
    common.add_argument("--target-idle-pss", type=float, default=300.0,
                        help="idle total PSS target in MiB (default: 300)")
    common.add_argument("--target-idle-cpu", type=float, default=1.0,
                        help="idle total CPU target, %% of one core (default: 1)")
    common.add_argument("--target-idle-gpu", type=float, default=5.0,
                        help="idle GPU render busy threshold, %% (default: 5)")
    common.add_argument("--target-idle-webkit-cpu", type=float, default=2.0,
                        help="WebKit CPU threshold when GPU counters are missing (default: 2)")
    common.add_argument("--target-idle-frame-wakeups", type=float, default=20.0,
                        help="idle compositor+Skia wakeups/s threshold (default: 20; "
                             "60 fps is about 60/s)")
    common.add_argument("--target-idle-frame-cpu", type=float, default=2.0,
                        help="idle compositor+Skia CPU threshold, %% of one core (default: 2)")
    common.add_argument("--target-idle-busy-fraction", type=float, default=0.05,
                        help="diagnostic: fraction of idle ticks allowed to render >1 ms "
                             "(reported, not a pass gate; default: 0.05)")
    common.add_argument("--target-heavy-pss", type=float, default=800.0,
                        help="heavy total PSS target in MiB (default: 800)")

    parser = argparse.ArgumentParser(
        description="Measure codeg's RAM, CPU and GPU use (Linux).",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "examples:\n"
            "  measure.py launch --binary /usr/bin/codeg --profile idle --label idle-release\n"
            "  measure.py launch --binary src-tauri/target/debug/codeg --profile idle\n"
            "  measure.py attach --pid 1234 --profile heavy --duration 30\n"
            "  measure.py attach --profile heavy --workload-cmd 'codeg-cli -a claude_code -p ok'\n"
        ),
    )
    sub = parser.add_subparsers(dest="command", required=True)

    launch_p = sub.add_parser("launch", parents=[common],
                              help="start an isolated instance, sample it, stop it")
    launch_p.add_argument("--binary", required=True, help="codeg desktop binary")
    launch_p.add_argument("--data-dir", default=None,
                          help="data directory (default: a temporary directory)")
    launch_p.add_argument("--launch-timeout", type=float, default=60.0,
                          help="seconds to wait for the window (default: 60)")
    launch_p.add_argument("--no-isolate", action="store_true",
                          help="share the user's XDG directories (default: isolate)")
    launch_p.add_argument("--no-private-bus", action="store_true",
                          help="use the real session bus (default: private dbus-run-session)")
    launch_p.add_argument("--no-isolate-cgroup", action="store_true",
                          help="do not run in a transient systemd scope (default: isolate)")
    launch_p.add_argument("--keep-data", action="store_true",
                          help="keep the temporary data directory and its log")
    launch_p.add_argument("--keep-running", action="store_true",
                          help="do not stop the app after sampling")
    launch_p.add_argument("--arg", action="append", default=[],
                          help="extra argument for the app (repeatable)")
    launch_p.add_argument("--env", action="append", default=[],
                          help="extra environment KEY=VALUE (repeatable)")

    attach_p = sub.add_parser("attach", parents=[common],
                              help="sample a running instance (never kills it)")
    attach_p.add_argument("--pid", type=int, default=None, help="root process pid")
    attach_p.add_argument("--name", default="codeg",
                          help="process comm prefix to auto-detect (default: codeg)")
    return parser


def workload_environment(
    root: int,
    data_dir: Path | None,
    meta: dict,
    extra_env: dict[str, str] | None = None,
) -> dict[str, str]:
    env = os.environ.copy()
    # A benchmark started from inside Codeg inherits its endpoint file, which
    # outranks --data-dir/CODEG_URL in codeg-cli's discovery order. Left in
    # place, a workload would drive the owner's live app instead of the
    # measured instance.
    for key in (
        "CODEG_CLI_ENDPOINT_FILE",
        "CODEG_CLI_CALLER",
        "CODEG_URL",
        "CODEG_TOKEN",
        "CODEG_DATA_DIR",
        "CODEG_HOME",
    ):
        env.pop(key, None)
    if extra_env:
        env.update(extra_env)
    if data_dir:
        env["CODEG_DATA_DIR"] = str(data_dir)
        env["CODEG_PERF_DATA_DIR"] = str(data_dir)
        for name in ("codeg-cli", "codeg-cli-dev"):
            cli = data_dir / "cli" / "bin" / name
            if cli.exists():
                env["CODEG_CLI"] = str(cli)
                break
        endpoint_file = data_dir / "cli" / f"endpoint-{root}.json"
        if endpoint_file.exists():
            env["CODEG_CLI_ENDPOINT_FILE"] = str(endpoint_file)
    env["CODEG_PERF_PID"] = str(root)
    endpoint = endpoint_for(root, read_environ(root)) or {}
    if endpoint.get("url"):
        env["CODEG_PERF_URL"] = endpoint["url"]
        env["CODEG_PERF_TOKEN"] = endpoint.get("token", "")
        env["CODEG_URL"] = endpoint["url"]
        env["CODEG_TOKEN"] = endpoint.get("token", "")
    if "CODEG_CLI" not in env:
        found = shutil.which("codeg-cli")
        if found:
            env["CODEG_CLI"] = found
    return env


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.duration <= 0 or args.interval <= 0:
        raise SystemExit("--duration and --interval must be positive")
    if args.settle is None:
        args.settle = 20.0 if args.command == "launch" else 2.0

    proc = None
    temporary = False
    unit = None
    data_dir: Path | None = None
    try:
        if args.command == "launch":
            root, proc, data_dir, meta, temporary, unit = launch(args)
        else:
            root, proc, data_dir, meta, temporary, unit = attach(args)

        if args.settle > 0:
            print(f"settling {args.settle:.0f}s ...", file=sys.stderr)
            time.sleep(args.settle)

        workload = None
        if args.workload_cmd:
            extra_env: dict[str, str] = {}
            for item in getattr(args, "env", []):
                key, sep, value = item.partition("=")
                if sep:
                    extra_env[key] = value
            env = workload_environment(root, data_dir, meta, extra_env)
            print(f"starting workload: {args.workload_cmd}", file=sys.stderr)
            workload = subprocess.Popen(
                ["/bin/sh", "-c", args.workload_cmd],
                cwd=args.workload_cwd,
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                stdin=subprocess.DEVNULL,
                start_new_session=True,
            )

        sampler = Sampler(root, os.getpid(), workload.pid if workload else None)
        deadline = time.monotonic() + args.duration
        sampler.tick()  # establishes the CPU/GPU baseline
        while time.monotonic() < deadline:
            time.sleep(min(args.interval, max(0.0, deadline - time.monotonic())))
            sampler.tick()

        if workload is not None:
            try:
                os.killpg(workload.pid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError):
                pass
            try:
                workload.wait(timeout=3)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(workload.pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    pass

        summary = sampler.summary()
        targets = evaluate_targets(args, summary, sampler)
        meta["loadavg_end"] = os.getloadavg()

        payload = {
            "schema": SCHEMA,
            "generated_at": datetime.now(timezone.utc).isoformat(),
            "label": args.label,
            "command": args.command,
            "config": {
                "duration_s": args.duration,
                "interval_s": args.interval,
                "settle_s": args.settle,
                "profile": args.profile,
                "target_scope": args.target_scope,
                "workload_cmd": args.workload_cmd,
                "targets": {
                    "idle_pss_mib": args.target_idle_pss,
                    "idle_cpu_pct_one_core": args.target_idle_cpu,
                    "idle_gpu_pct": args.target_idle_gpu,
                    "heavy_pss_mib": args.target_heavy_pss,
                },
            },
            "environment": meta,
            "sampling": {
                "samples": summary["samples"],
                "system_cpu_pct_median": _stats(
                    [r["system_cpu_pct"] for r in sampler.tick_reports
                     if r.get("system_cpu_pct") is not None]
                ),
            },
            "summary": summary,
            "targets": targets,
            "series": sampler.tick_reports,
        }
        output_path = write_output(args, payload)

        if args.json:
            print(json.dumps(payload, indent=2))
        else:
            print_report(args, meta, summary, targets, sampler, output_path)

        if args.fail_on_target and any(
            t.get("pass") is False for t in targets.values()
        ):
            return 1
        return 0
    finally:
        if args.command == "launch" and proc is not None:
            if args.keep_running:
                print(
                    f"left running: pid {root}, data dir {data_dir}",
                    file=sys.stderr,
                )
            else:
                terminate_launch(proc, root, data_dir, unit)  # type: ignore[arg-type]
                if temporary and not args.keep_data and data_dir is not None:
                    shutil.rmtree(data_dir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
