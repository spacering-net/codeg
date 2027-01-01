#!/usr/bin/env python3
"""Runs a built codeg-server against the official Claude Code, Codex, Pi,
OpenCode, Kimi Code, Cline, Grok and GitHub Copilot CLIs and the server in the
ZCode app, in throwaway homes, with a scripted model and no network. See
README.md.

    python3 -I scripts/agent-e2e/run.py --server DIR [--agent all]
        [--suite all] [--cli tested|latest|<version>|<folder>] [--work DIR]

Exit 0 when every check passed. Python 3.9 or newer, standard library only;
macOS and Linux, and a part of it on Windows.
"""

import argparse
import base64
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))  # -I leaves the script's own folder out
sys.dont_write_bytecode = True

import host_os  # noqa: E402
from harness import PROGRAM, Run  # noqa: E402
import suites_agents  # noqa: E402
import suites_commands  # noqa: E402
import suites_delivery  # noqa: E402
import suites_keep_all  # noqa: E402
import suites_provider  # noqa: E402
import suites_questions  # noqa: E402
import suites_restart  # noqa: E402
import suites_restart_goes_on  # noqa: E402
import suites_scheduled  # noqa: E402
import suites_sign_in  # noqa: E402
import suites_switch  # noqa: E402
from suites import SUITES  # noqa: E402

# These run in lanes of their own, the longest first, once the agents' other
# suites leave room for them.
BESIDE = (
    suites_switch,
    suites_agents,
    suites_commands,
    suites_restart_goes_on,
    suites_delivery,
    suites_keep_all,
    suites_restart,
    suites_scheduled,
    suites_questions,
    suites_sign_in,
)
for more in (*BESIDE, suites_provider):
    SUITES.update(more.SUITES)

CORE = HERE.parents[1] / "src-tauri/crates/codeg-core/src"
MANIFEST = CORE / "agents/manifest/bundled.json"
CATALOG = CORE / "agents/catalog/data"
PACKAGE = {
    "claude_code": "@anthropic-ai/claude-code",
    "codex": "@openai/codex",
    "pi": "@earendil-works/pi-coding-agent",
    "kimi_code": "@moonshot-ai/kimi-code",
    "cline": "cline",
    "grok": "@xai-official/grok",
    "copilot": "@github/copilot",
}
OPENCODE = "https://github.com/anomalyco/opencode/releases"
ZCODE = "https://cdn-zcode.z.ai/zcode/electron/releases"
# Where the app looks for its updates; the same version for every system.
ZCODE_NEWEST = "https://zcode.z.ai/api/v1/releases/electron/manifest?platform=linux-x64&channel=1"
AGENTS, ALL_SUITES, AT_ONCE = list(PROGRAM), list(SUITES), len(PROGRAM)
if host_os.WINDOWS:
    # What is known to hold there; ZCode's app isn't in an archive, but in an
    # installer. One agent after the other: a part of Codeg and of the CLIs
    # finds the account's own home, whatever the environment says.
    AGENTS = [agent for agent in PROGRAM if agent not in (*suites_provider.OWN, "zcode")]
    ALL_SUITES, AT_ONCE = ["basics", "trouble", "keep"], 1


def tested(agent):
    """The version Codeg installs. It doesn't install ZCode's app: there, the
    oldest one it takes."""
    if agent == "zcode" or agent in suites_provider.OWN:
        about = json.loads((CATALOG / f"{agent}.json").read_text("utf-8"))
        return about["floor_app_version" if agent == "zcode" else "tested_version"]
    return json.loads(MANIFEST.read_text("utf-8"))["agents"][agent][0]["tested"]


def download_env():
    """Not the caller's whole environment: it may hold credentials."""
    keep = ["PATH", "HOME", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY"]
    # One and the same on Windows.
    keep += [*host_os.SYSTEM, *host_os.PROFILE] if host_os.WINDOWS else ["http_proxy", "https_proxy", "no_proxy"]
    return {k: os.environ[k] for k in keep if k in os.environ}


def install(agent, version, work):
    """Downloads the CLI and returns its folder."""
    folder = work / "cli" / f"{agent}-{version}"
    folder.mkdir(parents=True, exist_ok=True)
    if agent == "open_code":
        opencode_release(version, folder)
    elif agent == "zcode":
        zcode_app(version, folder)
    else:
        npm_package(agent, version, folder, work)
    return folder


def download(address, path):
    curl = ["curl", "-fsSL", "--retry", "3", "-o", str(path), address]
    subprocess.run(curl, env=download_env(), check=True)


def opencode_release(version, folder):
    """OpenCode's build for this computer, checked against the sums released
    with it."""
    system = {"darwin": "darwin", "win32": "windows"}.get(sys.platform, "linux")
    machine = "arm64" if platform.machine().lower() in ("arm64", "aarch64") else "x64"
    name = f"opencode-{system}-{machine}" + (".tar.gz" if system == "linux" else ".zip")
    release = "latest/download" if version == "latest" else f"download/v{version}"
    for file in (name, "SHA256SUMS"):
        download(f"{OPENCODE}/{release}/{file}", folder / file)
    sums = dict(reversed(line.split()) for line in (folder / "SHA256SUMS").read_text().splitlines() if line.strip())
    archive = folder / name
    if hashlib.sha256(archive.read_bytes()).hexdigest() != sums[name]:
        raise SystemExit(f"{name} isn't what OpenCode released")
    # Only the program itself, wherever in the archive it is.
    binary = folder / f"opencode{host_os.EXE}"
    if system == "linux":
        with tarfile.open(archive) as t:
            data = t.extractfile(next(m for m in t if m.isfile() and Path(m.name).name == binary.name)).read()
    else:
        with zipfile.ZipFile(archive) as z:
            data = z.read(next(n for n in z.namelist() if Path(n).name == binary.name))
    binary.write_bytes(data)
    binary.chmod(0o755)


def zcode_app(version, folder):
    """ZCode's app for this computer, checked against the sum its own updates
    are checked against. It is unpacked, not started."""
    about = folder / "latest.yml"
    if version == "latest":
        download(ZCODE_NEWEST, about)
        version = zcode_version(about)
    mac = sys.platform == "darwin"
    machine = "arm64" if platform.machine() in ("arm64", "aarch64") else "x64"
    release = f"{ZCODE}/{version}/{'macos' if mac else 'linux'}-{machine}"
    download(f"{release}/latest.yml", about)
    files = re.findall(r"^  - url: (\S+)\n    sha512: (\S+)$", about.read_text("utf-8"), re.M)
    name, digest = next(file for file in files if file[0].endswith(".zip" if mac else ".deb"))
    archive = folder / "app"
    download(f"{release}/{name}", archive)
    if base64.b64encode(hashlib.sha512(archive.read_bytes()).digest()).decode() != digest:
        raise SystemExit(f"{name} isn't what ZCode released")
    unpack = ["ditto", "-x", "-k"] if mac else ["dpkg-deb", "-x"]
    subprocess.run([*unpack, str(archive), str(folder)], check=True)
    archive.unlink()


def zcode_version(about):
    return re.search(r"^version: (\d+\.\d+\.\d+)$", about.read_text("utf-8"), re.M).group(1)


def npm_package(agent, version, folder, work):
    """From npm, which checks every package against the registry's integrity;
    install scripts don't run."""
    env = {**download_env(), "npm_config_cache": str(work / "npm-cache" / agent)}
    spec = f"{PACKAGE[agent]}@{version}"
    flags = ["--ignore-scripts", "--no-audit", "--no-fund", "--registry", "https://registry.npmjs.org/"]
    npm = shutil.which(f"npm{host_os.CMD}") or "npm"
    subprocess.run([npm, "install", "--prefix", str(folder), *flags, spec], env=env, check=True)


def program(agent, folder):
    """The program installed in `folder`, and its version."""
    if agent == "open_code":
        path = folder / f"opencode{host_os.EXE}"
        # The home of its own that a run gives it isn't there yet.
        home, tmp = folder / "home", folder / "tmp"
        for one in (home, tmp):
            one.mkdir(exist_ok=True)
        env = {**host_os.system_env(), **host_os.home_env(home, tmp)}
        said = subprocess.run([str(path), "--version"], env=env, capture_output=True, text=True, check=True).stdout
        return path, re.search(r"\d+\.\d+\.\d+", said).group()
    if agent == "zcode":
        # A script, which needs what else is in the app.
        resources = "ZCode.app/Contents/Resources" if sys.platform == "darwin" else "opt/ZCode/resources"
        return (folder / resources / "glm/zcode.cjs").resolve(strict=True), zcode_version(folder / "latest.yml")
    modules = folder / "node_modules"
    said = json.loads((modules / PACKAGE[agent] / "package.json").read_text("utf-8"))["version"]
    if agent == "grok":
        # Its launcher unpacks the program, into the home, at the first start.
        launcher, env = str(modules / ".bin/grok"), {**download_env(), "HOME": str(folder)}
        subprocess.run([launcher, "--version"], env=env, capture_output=True, check=True)
        return (folder / ".grok/bin/grok").resolve(strict=True), said
    if agent != "claude_code":
        return modules / ".bin" / f"{PROGRAM[agent]}{host_os.CMD}", said
    # The package's own launcher needs its install script; this is what that
    # puts in place.
    found = sorted((modules / "@anthropic-ai").glob(f"claude-code-*/claude{host_os.EXE}"))
    if not found:
        raise SystemExit(f"no Claude build for this computer under {modules}")
    return found[0], said


def suites_for(agent, suite):
    """What `suite` means for the agent: one with settings in
    suites_provider.py has the scenes there, any other has all the rest, but
    those of a file in BESIDE only when it is named there."""
    every = ALL_SUITES if suite == "all" else [suite]
    every = [name for name in every if (name in suites_provider.SUITES) == (agent in suites_provider.OWN)]
    return [name for name in every if all(agent in more.AGENTS for more in BESIDE if name in more.SUITES)]


def others_for(agent, suite):
    """The agents that `suite` needs beside the one it is for."""
    return suites_switch.AGENTS[agent] if suite in suites_switch.SUITES else ()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--server", required=True, type=Path, help="the folder with codeg-server and codeg-mcp")
    parser.add_argument("--agent", default="all", choices=["all", *AGENTS])
    parser.add_argument("--suite", default="all", choices=["all", *ALL_SUITES])
    parser.add_argument("--cli", default="tested", help="tested, latest, a version, or a folder it was installed in; "
                        "other agents a suite needs are the tested ones, or the latest")
    parser.add_argument("--work", type=Path, default=Path("agent-e2e-work"))
    args = parser.parse_args()
    # What the agents say isn't all in the code page of Windows.
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    work = args.work.resolve()
    if not re.fullmatch(r"tested|latest|\d+\.\d+\.\d+", args.cli) and not Path(args.cli).is_dir():
        parser.error(f"--cli {args.cli}: not a version or a folder")

    def find(agent):
        cli = args.cli if agent in agents or args.cli == "latest" else "tested"
        if Path(cli).is_dir():
            return program(agent, Path(cli).resolve())
        return program(agent, install(agent, tested(agent) if cli == "tested" else cli, work))

    def one_lane(lane):
        agent, names = lane
        path, version = programs[agent]
        failed = []
        for name in names:
            run = Run(agent, name, path, args.server.resolve(), work / "run")
            run.others = {other: programs[other][0] for other in others_for(agent, name)}
            run.say("version", version)
            try:
                SUITES[name](run)
            except Exception as error:
                run.check(False, f"aborted: {type(error).__name__}: {error}")
            failed += [f"{agent} {version}, {name}: {what}" for what in run.finish()]
        return failed

    agents = [a for a in AGENTS if args.agent in ("all", a) and suites_for(a, args.suite)]
    if not agents:
        parser.error(f"--suite {args.suite}: not for {args.agent}")
    beside = [name for more in BESIDE for name in more.SUITES]
    lanes = [(a, [name for name in suites_for(a, args.suite) if name not in beside]) for a in agents]
    lanes += [(a, [name]) for name in beside for a in agents if name in suites_for(a, args.suite)]
    lanes = [(a, names) for a, names in lanes if names]
    needed = {a for agent, names in lanes for name in names for a in (agent, *others_for(agent, name))}
    with ThreadPoolExecutor(AT_ONCE) as pool:
        # The CLIs are downloaded before anything runs: a run has no network.
        programs = dict(zip(needed, pool.map(find, needed)))
        # Side by side, each run in its own home on its own ports.
        failed = [line for lines in pool.map(one_lane, lanes) for line in lines]

    print(f"\n{len(failed)} failed" if failed else "\nall passed")
    for line in failed:
        print(" ", line)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
