#!/usr/bin/env python3
"""Runs a built codeg-server against the official Claude Code, Codex and Pi
CLIs, in throwaway homes, with a scripted model and no network. See README.md.

    python3 -I scripts/agent-e2e/run.py --server DIR [--agent all]
        [--suite all] [--cli tested|latest|<version>|<folder>] [--work DIR]

Exit 0 when every check passed. Python 3.9 or newer, standard library only;
macOS and Linux.
"""

import argparse
import json
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))  # -I leaves the script's own folder out
sys.dont_write_bytecode = True

from harness import PROGRAM, Run  # noqa: E402
from suites import SUITES  # noqa: E402

MANIFEST = HERE.parents[1] / "src-tauri/crates/codeg-core/src/agents/manifest/bundled.json"
PACKAGE = {
    "claude_code": "@anthropic-ai/claude-code",
    "codex": "@openai/codex",
    "pi": "@earendil-works/pi-coding-agent",
}


def tested(agent):
    """The version Codeg installs."""
    return json.loads(MANIFEST.read_text())["agents"][agent][0]["tested"]


def install(agent, version, work):
    """The CLI from npm, which checks every package against the registry's
    integrity; install scripts don't run. Returns its folder."""
    folder = work / "cli" / f"{agent}-{version}"
    folder.mkdir(parents=True, exist_ok=True)
    # Not the caller's whole environment: it may hold credentials.
    keep = ("PATH", "HOME", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "no_proxy")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    env["npm_config_cache"] = str(work / "npm-cache" / agent)
    spec = f"{PACKAGE[agent]}@{version}"
    flags = ["--ignore-scripts", "--no-audit", "--no-fund", "--registry", "https://registry.npmjs.org/"]
    subprocess.run(["npm", "install", "--prefix", str(folder), *flags, spec], env=env, check=True)
    return folder


def program(agent, folder):
    """The program of an npm install in `folder`, and its version."""
    modules = folder / "node_modules"
    said = json.loads((modules / PACKAGE[agent] / "package.json").read_text())["version"]
    if agent != "claude_code":
        return modules / ".bin" / PROGRAM[agent], said
    # The package's own launcher needs its install script; this is what that
    # puts in place.
    found = sorted((modules / "@anthropic-ai").glob("claude-code-*/claude"))
    if not found:
        raise SystemExit(f"no Claude build for this computer under {modules}")
    return found[0], said


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--server", required=True, type=Path, help="the folder with codeg-server and codeg-mcp")
    parser.add_argument("--agent", default="all", choices=["all", *PROGRAM])
    parser.add_argument("--suite", default="all", choices=["all", *SUITES])
    parser.add_argument("--cli", default="tested", help="tested, latest, a version, or a folder it was installed in")
    parser.add_argument("--work", type=Path, default=Path("agent-e2e-work"))
    args = parser.parse_args()
    work = args.work.resolve()
    if not re.fullmatch(r"tested|latest|\d+\.\d+\.\d+", args.cli) and not Path(args.cli).is_dir():
        parser.error(f"--cli {args.cli}: not a version or a folder")

    def one_agent(agent):
        # Its CLI is downloaded before anything runs: a run has no network.
        if Path(args.cli).is_dir():
            folder = Path(args.cli).resolve()
        else:
            folder = install(agent, tested(agent) if args.cli == "tested" else args.cli, work)
        path, version = program(agent, folder)
        failed = []
        for name in SUITES if args.suite == "all" else [args.suite]:
            run = Run(agent, name, path, args.server.resolve(), work / "run")
            run.say("version", version)
            try:
                SUITES[name](run)
            except Exception as error:
                run.check(False, f"aborted: {type(error).__name__}: {error}")
            failed += [f"{agent} {version}, {name}: {what}" for what in run.finish()]
        return failed

    # Side by side, each in its own home on its own ports.
    agents = list(PROGRAM) if args.agent == "all" else [args.agent]
    with ThreadPoolExecutor(len(agents)) as pool:
        failed = [line for lines in pool.map(one_agent, agents) for line in lines]

    print(f"\n{len(failed)} failed" if failed else "\nall passed")
    for line in failed:
        print(" ", line)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
