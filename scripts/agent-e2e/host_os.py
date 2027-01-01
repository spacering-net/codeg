"""What differs between the systems a run is on: its processes, how one is
asked to end or killed, what a program needs from the environment, what the
files are called. (Not platform.py: Python has a module of that name.)"""

import os
import shutil
import signal
import subprocess
import sys
from pathlib import Path

WINDOWS = sys.platform == "win32"
MACOS = sys.platform == "darwin"
# Every time limit is multiplied by this. Processes start slower on Windows,
# and each look at them takes seconds.
PACE = 3 if WINDOWS else 1
# There every signal but Ctrl+C and Ctrl+Break ends the process at once.
KILL = signal.SIGTERM if WINDOWS else signal.SIGKILL
# What programs and npm's scripts end in.
EXE, CMD = (".exe", ".cmd") if WINDOWS else ("", "")
# What programs on Windows need to start or to find others. No credentials.
SYSTEM = (
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "USERNAME",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
)
# Where npm finds its settings and its cache there.
PROFILE = ("USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP")


# --- environment ------------------------------------------------------------


def system_env():
    """What a program can't do without."""
    if not WINDOWS:
        return {"PATH": "/usr/bin:/bin"}
    env = {k: os.environ[k] for k in SYSTEM if k in os.environ}
    return {**env, "PATH": os.pathsep.join(system_folders())}


def system_folders():
    system32 = Path(os.environ["SYSTEMROOT"]) / "System32"
    return [str(d) for d in (system32, system32.parent, system32 / "Wbem", system32 / "WindowsPowerShell/v1.0")]


def git_folder():
    """Git for Windows brings the Bash that Claude Code and Pi run commands in,
    and the programs the scripted commands use."""
    git = shutil.which("git")
    for folder in Path(git).parents if git else ():
        if (folder / "bin/bash.exe").exists() and (folder / "usr/bin").is_dir():
            return folder
    raise SystemExit("Git for Windows is needed")


def path_with(folder, program, name):
    """A PATH with `program` as `name`, Node, and what comes with the system.
    `folder` takes the links to them."""
    if WINDOWS:
        # No links: a script starts what lies beside it. Git's Bash comes
        # before the system's, which only starts Linux, and its other programs
        # last, because some are called like the system's.
        git, node = git_folder(), Path(shutil.which("node")).parent
        first = [Path(program).parent, node, git / "cmd", git / "bin"]
        return os.pathsep.join([*map(str, first), *system_folders(), str(git / "usr/bin")])
    (folder / name).symlink_to(program)
    for tool in ("node", "npm", "npx"):
        if found := shutil.which(tool):
            (folder / tool).symlink_to(found)
    return f"{folder}:/usr/bin:/bin:/usr/sbin:/sbin"


def home_env(home, tmp):
    """`home` as the home folder. On Windows Codeg and the CLIs written in Rust
    ask the system for it, not the environment, so each CLI's own folder is
    named as well."""
    if not WINDOWS:
        return {"HOME": str(home), "TMPDIR": str(tmp), "LANG": "en_US.UTF-8", "SHELL": "/bin/bash"}
    folders = {
        "HOME": home,
        "USERPROFILE": home,
        "APPDATA": home / "AppData/Roaming",
        "LOCALAPPDATA": home / "AppData/Local",
        "TEMP": tmp,
        "TMP": tmp,
        "CLAUDE_CONFIG_DIR": home / ".claude",
        "CODEX_HOME": home / ".codex",
        "PI_CODING_AGENT_DIR": home / ".pi/agent",
    }
    for folder in folders.values():
        folder.mkdir(parents=True, exist_ok=True)
    return {**system_env(), **{k: str(folder) for k, folder in folders.items()}}


# --- processes --------------------------------------------------------------

# A line for each: its id, its parent's, its command. Windows keeps the id of a
# parent that is gone, and gives it to another process: one that is younger
# than its child is not the parent. A conhost.exe goes with the program whose
# console it is. The module is named because PowerShell, without a cache of what
# is in which, reads all there are to find the one command.
WINDOWS_PROCESSES = r"""
Import-Module "$PSHOME\Modules\CimCmdlets"
$all = @{}
Get-CimInstance Win32_Process | ForEach-Object { $all[$_.ProcessId] = $_ }
foreach ($one in $all.Values) {
  if ($one.Name -eq 'conhost.exe') { continue }
  $parent = $all[$one.ParentProcessId]
  $from = 0
  if ($parent -and $parent.CreationDate -le $one.CreationDate) { $from = $parent.ProcessId }
  $command = $one.CommandLine
  if (-not $command) { $command = $one.Name }
  '{0} {1} {2}' -f $one.ProcessId, $from, ($command -replace '\s+', ' ')
}
"""


def processes():
    """{pid: (parent, command)} of this computer."""
    if WINDOWS:
        powershell = str(Path(os.environ["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe")
        ask = [powershell, "-NoProfile", "-NonInteractive", "-Command", WINDOWS_PROCESSES]
        said = subprocess.run(ask, env=system_env(), capture_output=True, check=True).stdout
        lines = said.decode("utf-8", errors="replace").splitlines()
    else:
        ask = ["ps", "-axo", "pid,ppid,command"]
        lines = subprocess.run(ask, capture_output=True, text=True).stdout.splitlines()[1:]
    rows = (line.split(None, 2) for line in lines)
    return {int(r[0]): (int(r[1]), r[2]) for r in rows if len(r) == 3}


def runs(line, command):
    """Whether the process with this command line runs `command`: as a program,
    or on Windows also as the shell it was given to, where `sleep` is
    PowerShell's own."""
    return command in line if WINDOWS else line.strip().endswith(command)


def own_group():
    """For Popen: a process that can be asked to end, or ended with all it
    started, without this one."""
    if WINDOWS:
        return {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP}
    return {"start_new_session": True}


def ask_to_end(process):
    process.send_signal(signal.CTRL_BREAK_EVENT if WINDOWS else signal.SIGTERM)


def end_group(process):
    """Ends a process that has its `own_group`, and what it started."""
    if WINDOWS:
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(process.pid)], capture_output=True)
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        pass


def send(pids, sig):
    """The signal to each that is still there."""
    # Windows has no error of its own for one that is gone or just ending.
    gone = OSError if WINDOWS else ProcessLookupError
    for p in pids:
        try:
            os.kill(p, sig)
        except gone:
            pass
