#!/usr/bin/env python3
"""Self-test of the checkpoint scripts on the samples in testdata/.

Runs no cargo, pnpm, tsc or vitest: the Python scripts run on sample inputs
(cargo JSON diagnostics, a `cargo test` failure log, tsc/ESLint output, a
vitest json report, i18n fragments) and on throwaway git repositories; the
shell scripts get `bash -n` and `--dry-run`. Scratch files go to
testdata/_scratch (removed afterwards; EXT_SELFTEST_KEEP=1 keeps them).

    python3 scripts/ext/selftest.py [-v]
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import unittest

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import common  # noqa: E402
from common import Ownership, Position, TestsIndex, ToolError  # noqa: E402

TD = os.path.join(HERE, "testdata")
SCRATCH = os.environ.get("EXT_SELFTEST_TMP") or os.path.join(TD, "_scratch")
PY = sys.executable
BASH = "/bin/bash"
CODEG_REAL = os.path.dirname(os.path.dirname(HERE))


def scratch(name: str) -> str:
    path = os.path.join(SCRATCH, name)
    shutil.rmtree(path, ignore_errors=True)
    os.makedirs(path)
    return path


def read(path: str) -> str:
    with open(path, encoding="utf-8", newline="") as f:
        return f.read()


def write(path: str, text: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write(text)


def run(cmd, env=None, cwd=None, stdin=None):
    full_env = dict(os.environ)
    full_env["PYTHONDONTWRITEBYTECODE"] = "1"
    if env:
        full_env.update(env)
    return subprocess.run(cmd, capture_output=True, text=True, env=full_env, cwd=cwd, input=stdin)


GIT_ID = ["-c", "user.name=selftest", "-c", "user.email=selftest@example.invalid",
          "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"]


def git(repo: str, *args: str) -> str:
    proc = subprocess.run(["git", *GIT_ID, "-C", repo, *args], capture_output=True, text=True)
    if proc.returncode != 0:
        raise AssertionError(f"git {' '.join(args)}: {proc.stderr}")
    return proc.stdout.strip()


def commit_all(repo: str, msg: str) -> str:
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", msg)
    return git(repo, "rev-parse", "HEAD")


# ── merge-i18n.py ──────────────────────────────────────────────────────────


class MergeI18nTest(unittest.TestCase):
    MERGE = os.path.join(HERE, "merge-i18n.py")

    def setUp(self):
        self.dir = scratch("i18n-" + self._testMethodName)
        self.msgs = os.path.join(self.dir, "messages")

    def merge(self, fragments: str, *extra: str):
        return run([PY, self.MERGE, "--fragments", os.path.join(TD, "i18n", fragments),
                    "--messages", self.msgs, *extra])

    def use(self, which: str) -> dict:
        shutil.copytree(os.path.join(TD, "i18n", which), self.msgs)
        return {n: read(os.path.join(self.msgs, n)) for n in os.listdir(self.msgs)}

    def test_merges_subtrees_and_keeps_every_other_byte(self):
        before = self.use("messages")
        r = self.merge("ok")
        self.assertEqual(r.returncode, 0, r.stderr)
        for name, old in before.items():
            loc = name[:-5]
            new = read(os.path.join(self.msgs, name))
            data = json.loads(new)
            self.assertEqual(list(data["extensions"]), ["F0", "U1", "X3"])
            frag = json.loads(read(os.path.join(TD, "i18n", "ok", "U1.json")))
            self.assertEqual(data["extensions"]["U1"], frag[loc])
            self.assertEqual(data["extensions"]["X3"], {})
            # Everything up to the end of the last old member is untouched.
            cut = old.rstrip()[:-1].rstrip()
            self.assertTrue(new.startswith(cut), name)
            self.assertTrue(new.endswith("\n  }\n}\n"), name)
            self.assertNotIn("\\u", new)
            # Same layout as the app's locale files (json.dumps, 2 spaces).
            self.assertEqual(new, json.dumps(data, indent=2, ensure_ascii=False) + "\n")
            del data["extensions"]
            self.assertEqual(data, json.loads(old))
        after = {n: read(os.path.join(self.msgs, n)) for n in before}
        r = self.merge("ok")
        self.assertEqual(r.returncode, 0)
        self.assertIn("已是最新", r.stdout)
        self.assertEqual(after, {n: read(os.path.join(self.msgs, n)) for n in before})
        self.assertEqual(self.merge("ok", "--check").returncode, 0)

    def test_check_lists_changes_and_writes_nothing(self):
        before = self.use("messages")
        r = self.merge("ok", "--check")
        self.assertEqual(r.returncode, 3)
        for name in before:
            self.assertIn(name, r.stdout)
            self.assertEqual(before[name], read(os.path.join(self.msgs, name)))

    def test_existing_block_replaced_in_place_and_orphans_kept(self):
        before = self.use("messages-existing")
        r = self.merge("ok")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("extensions.OLD", r.stderr)
        for name, old in before.items():
            loc = name[:-5]
            new = read(os.path.join(self.msgs, name))
            data = json.loads(new)
            self.assertEqual(list(data["extensions"]), ["OLD", "U1", "F0", "X3"])
            self.assertEqual(data["extensions"]["OLD"], json.loads(old)["extensions"]["OLD"])
            frag = json.loads(read(os.path.join(TD, "i18n", "ok", "U1.json")))
            self.assertEqual(data["extensions"]["U1"], frag[loc])
            head = old[: old.index('"U1"')]
            self.assertTrue(new.startswith(head), name)

    def test_invalid_fragments_are_all_reported_and_nothing_is_written(self):
        before = self.use("messages")
        r = self.merge("bad")
        self.assertEqual(r.returncode, 1)
        for expected in [
            "BAD.json: 不是合法的 JSON",
            "FR.json [en]: 重复的键 title",
            "FR.json [ja]: 键 panel 在 en 里是对象，这里是字符串",
            "U4.json: 缺语言 ja",
            "U5.json: 多出语言 fr",
            "U5.json [ja]: 缺键 panel.empty",
            "U5.json [zh-CN]: 缺键 k2",
            "U5.json [zh-CN]: 多出键 k3",
            "U6.json [en]: 键 count 应该是字符串，实际是数字",
            "U6.json [en]: 键 list 应该是字符串，实际是数组",
            "U6.json [en]: 键名 'a.b' 含有「.」",
            "X.9.json: 文件名不是合法的开发流代号",
        ]:
            self.assertIn(expected, r.stderr)
        self.assertNotIn("panel.x", r.stderr)  # under the mismatch: not repeated
        self.assertNotIn("F0.json", r.stderr)  # the valid one
        for name in before:
            self.assertEqual(before[name], read(os.path.join(self.msgs, name)))


# ── ownership.tsv / tests.tsv ──────────────────────────────────────────────


class OwnershipTest(unittest.TestCase):
    own = Ownership.load(os.path.join(TD, "route", "ownership.tsv"))
    W0 = Position("0", 0)
    W1 = Position("3", 1)

    def owner(self, path, pos, repo="codeg"):
        return self.own.owner(repo, path, pos)

    def test_wave_zero_and_wave_one_owners(self):
        cases = [
            ("src-tauri/crates/codeg-extension/src/gate.rs", "K0a-3", "INT"),
            ("src-tauri/crates/codeg-extension/src/platform/unix.rs", "K0a-1", "PF"),
            ("src-tauri/crates/codeg-extension/src/manifest/validate.rs", "K0a-1", "INT"),
            ("src-tauri/crates/codeg-extension/src/testing/cli_wire.rs", "K0a-2", "INT"),
            ("src/i18n/messages/en.json", "INT", "INT"),
            ("src/i18n/extensions/U1.json", "F0", "U1"),
            ("scripts/ext/gen-extension-types.mjs", "F0", "INT"),
            ("scripts/ext/route-errors.py", "INT", "INT"),
            ("src-tauri/crates/codeg-harness/src/harness/extensions/store.rs", "K0b-hc", "I0"),
            ("src-tauri/crates/codeg-harness/src/harness/extensions/mod.rs", "K0b-hc", "INT"),
            ("src-tauri/crates/codeg-harness/src/harness/extensions/sources/npm.rs", "K0b-hc", "I2"),
            ("src-tauri/crates/codeg-harness/src/harness/extensions/sources/mod.rs", "K0b-hc", "INT"),
            ("src-tauri/apps/codeg-cli/src/extension/init.rs", "K0b-hc", "C1"),
            ("src-tauri/apps/codeg-cli/src/extension/dev.rs", "K0b-hc", "C2"),
            ("src-tauri/apps/codeg-cli/src/extension/mod.rs", "K0b-hc", "INT"),
            ("src-tauri/crates/codeg-work/src/work_task/engine.rs", "K0b-P", "EV"),
            ("src-tauri/src/extensions/gateway/methods/usage.rs", "K0b-rt", "M3"),
            ("src/components/extensions/frame/index.tsx", "F0", "FR"),
            ("src/components/extensions/command-palette.tsx", "F0", "U3"),
        ]
        for path, w0, w1 in cases:
            self.assertEqual(self.owner(path, self.W0).code, w0, path)
            self.assertEqual(self.owner(path, self.W1).code, w1, path)
        self.assertEqual(self.owner("src/index.ts", self.W0, "sdk").code, "SDK0")
        self.assertEqual(self.owner("src/index.ts", self.W1, "sdk").code, "SDK")

    def test_shared_files(self):
        m = self.owner("src-tauri/crates/codeg-acp/src/acp/connection.rs", self.W0)
        self.assertEqual((m.code, m.also), ("K0b-L", ["K0b-P"]))
        m = self.owner("src-tauri/crates/codeg-acp/src/acp/connection.rs", self.W1)
        self.assertEqual((m.code, m.also), ("X1", []))  # "P2、P3、X2 只经接缝" is not co-ownership
        m = self.owner("src-tauri/crates/codeg-acp/src/acp/session_state.rs", self.W1)
        self.assertEqual((m.code, m.also), ("X1", ["X2"]))
        self.assertEqual(m.shared_note(), "共有文件，另见 X2")

    def test_unmatched_path_goes_to_the_integrator(self):
        self.assertIsNone(self.own.match("codeg", "README.md", self.W1))
        m = self.owner("README.md", self.W1)
        self.assertEqual((m.code, m.rule), ("INT", None))

    def test_ties_go_to_the_first_row(self):
        own = Ownership.parse("codeg\tsrc/a/**\tA\tW1-\ncodeg\tsrc/a/**\tB\tW1-\ncodeg\tsrc/a/x.ts\tC\tW0\n")
        m = own.owner("codeg", "src/a/x.ts", self.W1)
        self.assertEqual((m.code, m.also), ("A", ["B"]))
        self.assertEqual(own.owner("codeg", "src/a/x.ts", self.W0).code, "C")

    def test_validity(self):
        v = common.parse_validity
        self.assertEqual(v(""), (None, None))
        self.assertEqual(v("W0"), ("W0", "W0"))
        self.assertEqual(v("W1-"), ("W1", None))
        self.assertEqual(v("W1-W1"), ("W1", "W1"))
        holds = common.validity_holds
        self.assertTrue(holds(v("W1-W1"), Position("4", 1)))
        self.assertFalse(holds(v("W1-W1"), Position("2.0", 2)))
        self.assertFalse(holds(v("CP3-"), Position("2", 1)))
        self.assertTrue(holds(v("CP3-"), Position("3", 1)))
        self.assertTrue(holds(v("CP3-"), Position("3.1", 1)))
        self.assertFalse(holds(v("W0"), Position("1", 1)))
        self.assertTrue(holds(v("-CP2"), Position("2", 1)))
        with self.assertRaises(ToolError):
            v("X1")

    def test_globs(self):
        g = common.glob_to_regex
        self.assertTrue(g("src/*.ts").match("src/a.ts"))
        self.assertFalse(g("src/*.ts").match("src/a/b.ts"))
        self.assertTrue(g("**/x.rs").match("x.rs"))
        self.assertTrue(g("**/x.rs").match("a/b/x.rs"))
        self.assertTrue(g("a/**").match("a/b/c"))
        self.assertTrue(g("crates/*/Cargo.toml").match("crates/codeg-acp/Cargo.toml"))
        self.assertFalse(g("crates/*/Cargo.toml").match("crates/a/b/Cargo.toml"))
        self.assertEqual(common.literal_prefix_len("src/a/**"), len("src/a/"))

    def test_default_wave(self):
        self.assertEqual(common.default_wave("0"), 0)
        self.assertEqual(common.default_wave("5"), 1)
        self.assertEqual(common.default_wave("2.0"), 2)

    def test_tests_index(self):
        t = TestsIndex.load(os.path.join(TD, "route", "tests.tsv"))
        self.assertEqual(t.find_rust("codeg-acp", "acp::ext_permission::tests::settles_once").code, "X1")
        self.assertEqual(t.find_rust(None, "settles_once").code, "X1")
        self.assertIsNone(t.find_rust("codeg-acp", "acp::tests::not_settles_once"))
        two = TestsIndex.parse("codeg\ta\tdup\tX\ncodeg\tb\tdup\tY\n")
        self.assertIsNone(two.find_rust(None, "m::dup"))
        self.assertEqual(two.find_rust("b", "m::dup").code, "Y")
        self.assertEqual(t.find_named("codeg", "vitest", ["x", "applies deltas in seq order"]).code, "U2")


# ── cargo-filter, summary, small helpers ───────────────────────────────────


class CpToolTest(unittest.TestCase):
    TOOL = os.path.join(HERE, "cp_tool.py")

    def test_cargo_filter_splits_json_and_text(self):
        d = scratch("filter")
        j, log, stats = (os.path.join(d, n) for n in ("s.json", "s.log", "s.stats"))
        write(log, "##[cp] header\n")
        r = run([PY, self.TOOL, "cargo-filter", "--json", j, "--log", log, "--stats", stats],
                stdin=read(os.path.join(TD, "cargo-filter", "raw.txt")))
        self.assertEqual(r.returncode, 0, r.stderr)
        for line in read(j).splitlines():
            self.assertIn("reason", json.loads(line))
        text = read(log)
        self.assertTrue(text.startswith("##[cp] header\n"))
        self.assertIn("error[E0308]: mismatched types\n  --> crates/codeg-acp/src/acp/ext_launch.rs:41:41", text)
        self.assertIn("Running unittests src/lib.rs (target/debug/deps/codeg_acp-1a2b3c4d5e6f7a80)", text)
        self.assertIn("##[cp] build-finished success=false", text)
        self.assertNotIn('{"reason"', text)
        self.assertEqual(read(stats).split(), ["5", "1", "6"])  # errors, warnings, failed tests

    def test_summary_merges_runs(self):
        d = scratch("summary")
        run1, run2 = os.path.join(d, "r1"), os.path.join(d, "r2")
        write(run1, "check-desktop\tfail\t70\tcargo\tcodeg\terrors\ntsc\tpass\t5\ttsc\tcodeg\t\n")
        write(run2, "check-desktop\tpass\t65\tcargo\tcodeg\t\n")
        order = "check-desktop check-server tsc"
        r = run([PY, self.TOOL, "summary", "--dir", d, "--run", run1, "--order", order])
        self.assertEqual(r.returncode, 1)
        r = run([PY, self.TOOL, "summary", "--dir", d, "--run", run2, "--order", order])
        self.assertEqual(r.returncode, 0)
        self.assertIn("通过（上次）", r.stdout)
        rows = [line.split("\t") for line in read(os.path.join(d, "summary.tsv")).splitlines()[1:]]
        self.assertEqual([(x[0], x[1]) for x in rows], [("check-desktop", "pass"), ("tsc", "pass")])

    def test_pkg_script_and_sha256(self):
        d = scratch("pkg")
        write(os.path.join(d, "package.json"), '{"scripts": {"check": "tsc", "ci": "x"}}\n')
        r = run([PY, self.TOOL, "pkg-script", os.path.join(d, "package.json"), "typecheck", "check"])
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "check"))
        r = run([PY, self.TOOL, "pkg-script", os.path.join(d, "package.json"), "test"])
        self.assertEqual(r.returncode, 1)
        r = run([PY, self.TOOL, "sha256", os.path.join(d, "package.json")])
        want = hashlib.sha256(read(os.path.join(d, "package.json")).encode()).hexdigest()
        self.assertEqual(r.stdout.strip(), want)

    def test_set_sdk_dep_changes_only_the_value(self):
        d = scratch("examples-dep")
        ex = os.path.join(d, "codeg-extensions")
        pack = os.path.join(d, "codeg-extension-sdk", ".pack", "codeg-extension-cp9.tgz")
        root_pj = ('{\n    "name": "codeg-extensions",\n    "private": true,\n    "devDependencies": {\n'
                   '        "@spacering-net/codeg-extension": "file:../codeg-extension-sdk/.pack/codeg-extension-cp8.tgz",\n'
                   '        "esbuild": "0.25.0"\n    },\n    "peerDependencies": {"@spacering-net/codeg-extension": "*"}\n}\n')
        write(os.path.join(ex, "package.json"), root_pj)
        write(os.path.join(ex, "jira", "package.json"), '{"dependencies": {"@spacering-net/codeg-extension": "0.1.0"}}\n')
        write(os.path.join(ex, "theme-dusk", "package.json"), '{"name": "theme"}\n')
        r = run([PY, self.TOOL, "set-sdk-dep", "--examples", ex, "--pack", pack, "--dry-run"])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(read(os.path.join(ex, "package.json")), root_pj)
        r = run([PY, self.TOOL, "set-sdk-dep", "--examples", ex, "--pack", pack])
        self.assertEqual(r.stdout.split(), ["package.json", "jira/package.json"])
        self.assertEqual(read(os.path.join(ex, "package.json")),
                         root_pj.replace("cp8.tgz", "cp9.tgz"))
        self.assertEqual(json.loads(read(os.path.join(ex, "jira", "package.json")))["dependencies"]["@spacering-net/codeg-extension"],
                         "file:../../codeg-extension-sdk/.pack/codeg-extension-cp9.tgz")
        r = run([PY, self.TOOL, "set-sdk-dep", "--examples", os.path.join(ex, "theme-dusk"), "--pack", pack])
        self.assertEqual(r.returncode, 2)


    def test_fixture_index_points_the_refs_at_this_checkpoint(self):
        d = scratch("fixture-index")
        ex = os.path.join(d, "codeg-extensions")
        index = ('{\n  "format": 1,\n  "extensions": [\n'
                 '    {"id": "codeg.jira", "versions": [\n'
                 '      {"version": "0.1.0", "source": {"github": "o/r/jira/dist#fixtures/cp-1"}},\n'
                 '      {"version": "0.1.1", "source": {"github": "o/r/jira/dist#fixtures/cp-1-next"}}\n'
                 '    ]},\n'
                 '    {"id": "codeg.dusk", "versions": [\n'
                 '      {"version": "0.1.0", "source": {"github": "o/r/dusk/dist#fixtures/cp-2.0"}},\n'
                 '      {"version": "0.0.9", "source": {"npm": "@spacering-net/codeg-extension-dusk@0.0.9"}}\n'
                 '    ]}\n  ]\n}\n')
        write(os.path.join(ex, "index.json"), index)
        out = os.path.join(d, "out.json")
        # --dry-run lists the changes and writes nothing.
        r = run([PY, self.TOOL, "fixture-index", "--examples", ex, "--cp", "3", "--out", out, "--dry-run"])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.splitlines(), [
            "codeg.jira 0.1.0：o/r/jira/dist#fixtures/cp-1 → o/r/jira/dist#fixtures/cp-3",
            "codeg.dusk 0.1.0：o/r/dusk/dist#fixtures/cp-2.0 → o/r/dusk/dist#fixtures/cp-3",
        ])
        self.assertFalse(os.path.exists(out))
        # Only those refs change; the source file is left alone.
        r = run([PY, self.TOOL, "fixture-index", "--examples", ex, "--cp", "3", "--out", out])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(read(out), index.replace("#fixtures/cp-1\"", "#fixtures/cp-3\"")
                         .replace("#fixtures/cp-2.0\"", "#fixtures/cp-3\""))
        self.assertEqual(read(os.path.join(ex, "index.json")), index)
        # Already this checkpoint's: nothing to say, nothing written.
        os.remove(out)
        write(os.path.join(ex, "index.json"), read(os.path.join(ex, "index.json")).replace("cp-1\"", "cp-3\"")
              .replace("cp-2.0\"", "cp-3\""))
        r = run([PY, self.TOOL, "fixture-index", "--examples", ex, "--cp", "3", "--out", out])
        self.assertEqual((r.returncode, r.stdout), (0, ""))
        self.assertFalse(os.path.exists(out))
        # No index.json: nothing to do; a bad checkpoint id: refused.
        r = run([PY, self.TOOL, "fixture-index", "--examples", d, "--cp", "3", "--out", out])
        self.assertEqual((r.returncode, r.stdout), (0, ""))
        r = run([PY, self.TOOL, "fixture-index", "--examples", ex, "--cp", "3x", "--out", out])
        self.assertEqual(r.returncode, 2)


# ── route-errors.py on the sample checkpoint ───────────────────────────────


class RouteErrorsTest(unittest.TestCase):
    ROUTE = os.path.join(HERE, "route-errors.py")

    @classmethod
    def setUpClass(cls):
        cls.dir = scratch("route")
        src = os.path.join(TD, "route")
        cls.codeg = os.path.join(cls.dir, "codeg")
        shutil.copytree(os.path.join(src, "codeg"), cls.codeg)

        def sub(a: str, b: str) -> None:
            write(b, read(a).replace("@CODEG@", cls.codeg))

        logs_src = os.path.join(src, "logs")
        for root, _, files in os.walk(logs_src):
            for f in files:
                a = os.path.join(root, f)
                sub(a, os.path.join(cls.dir, "logs", os.path.relpath(a, logs_src)))
        cls.coord = os.path.join(cls.dir, "coord")
        sub(os.path.join(src, "CP-9.json"), os.path.join(cls.coord, "checkpoints", "CP-9.json"))
        shutil.copy(os.path.join(src, "ownership.tsv"), os.path.join(cls.coord, "ownership.tsv"))
        shutil.copy(os.path.join(src, "tests.tsv"), os.path.join(cls.coord, "tests.tsv"))
        cls.out = os.path.join(cls.coord, "checkpoints", "CP-9")
        os.makedirs(cls.out)
        write(os.path.join(cls.out, "ZZ.md"), "<!-- generated by scripts/ext/route-errors.py; rerunning it replaces this file -->\nstale\n")
        write(os.path.join(cls.out, "notes.md"), "kept\n")
        cls.env = {"CODEG": cls.codeg, "COORD": cls.coord, "CP_LOGS": os.path.join(cls.dir, "logs")}
        cls.result = run([PY, cls.ROUTE, "9"], env=cls.env)

    def md(self, code: str) -> str:
        return read(os.path.join(self.out, f"{code}.md"))

    def test_runs_and_writes_one_file_per_stream(self):
        self.assertEqual(self.result.returncode, 0, self.result.stderr)
        names = sorted(os.listdir(self.out))
        for code in ["X1", "M1", "R2", "H", "I0", "I2", "I3", "P1", "P2", "G0", "EV", "FR", "U1", "U2",
                     "U3", "U4", "U5", "X3", "SDK", "S1", "INT", "SUMMARY"]:
            self.assertIn(f"{code}.md", names)
        self.assertNotIn("C1.md", names)
        self.assertNotIn("ZZ.md", names)  # stale generated file removed
        self.assertIn("notes.md", names)  # someone else's file kept

    def test_cargo_diagnostics_by_primary_span_and_dedup(self):
        x1 = self.md("X1")
        self.assertIn("error[E0308]: mismatched types", x1)
        self.assertIn("步骤：check-desktop、check-server", x1)  # once, from both steps
        self.assertEqual(x1.count("#### "), 3)
        self.assertIn("共有文件，另见 X2", x1)
        self.assertIn("修复起点", x1)
        self.assertIn("`cp/9`（`111111111111`）", x1)
        self.assertIn("error[E0425]", self.md("I2"))  # macro: the call site's file
        self.assertIn("src/extensions/mcp_relay.rs:12", self.md("P1"))
        self.assertIn("clippy::needless_return", self.md("EV"))
        h = self.md("H")
        self.assertIn("error[unused_imports]", h)  # the clippy error wins over the check warning
        self.assertIn("步骤：check-desktop、clippy-desktop", h)
        self.assertIn("rustfmt：diff at line 3", h)
        self.assertIn("src-tauri/src/extensions/events.rs", h)  # the out-of-bounds change

    def test_cross_file_diagnostics_are_copied_to_the_callee(self):
        m1 = self.md("M1")
        self.assertIn("抄送：R2（src-tauri/src/extensions/runtime/rpc.rs）", m1)
        self.assertIn("截掉 20 行", m1)  # long output cut at 60 lines
        r2 = self.md("R2")
        self.assertIn("## 抄送", r2)
        self.assertIn("归 M1；涉及你的：src-tauri/src/extensions/runtime/rpc.rs", r2)
        self.assertIn("涉及你的：src-tauri/crates/codeg-extension/src/hooks/session.rs", self.md("INT"))

    def test_failed_rust_tests(self):
        self.assertIn("settles_once", self.md("X1"))
        p2 = self.md("P2")  # tests.tsv wins over the panic's file (codeg-extension, INT)
        self.assertIn("lists_tools_for_token", p2)
        self.assertIn("tests.tsv", p2)
        self.assertIn("fifo_marks_started", self.md("R2"))
        g0 = self.md("G0")  # no panic location: guessed from the module path
        self.assertIn("denies_without_capability", g0)
        self.assertIn("src-tauri/src/extensions/gateway/mod.rs", g0)
        self.assertIn("install_rejects_when_record_changed_since_preview", self.md("I0"))
        integ = self.md("INT")
        self.assertIn("text::LocalizedText::resolve", integ)  # doc test
        self.assertIn("SIGABRT", integ)  # crashed test binary
        self.assertIn("error[E0463]", integ)  # no location
        self.assertIn("步骤 boundaries 失败", integ)
        self.assertIn("TS5023", integ)
        self.assertNotIn("aborting due to", integ)

    def test_frontend_and_other_repos(self):
        self.assertIn("TS2322", self.md("U4"))
        x3 = self.md("X3")
        self.assertIn("TS2339", x3)
        self.assertIn("Did you mean 'handles'?", x3)
        fr = self.md("FR")
        self.assertIn("'useState' is defined but never used", fr)
        self.assertIn("prettier：not formatted", fr)
        self.assertIn("Unexpected console statement", self.md("U3"))
        self.assertIn("applies deltas in seq order", self.md("U2"))
        self.assertIn("rejects unknown components", self.md("U5"))
        self.assertIn("测试文件没跑起来", self.md("U1"))
        self.assertIn("github.rs:42", self.md("I3"))
        sdk = self.md("SDK")
        self.assertIn("rejects a bad protocol version", sdk)
        self.assertIn("（sdk 仓库）", sdk)
        self.assertIn("TS2741", self.md("S1"))

    def test_summary(self):
        s = self.md("SUMMARY")
        self.assertIn("| check-desktop | 失败 | 10:12 |", s)
        streams = s.split("## 开发流")[1].split("## 整合者")[0]
        self.assertTrue(streams.index("| X1 |") < streams.index("| EV |") < streams.index("| U3 |"))
        self.assertIn("| INT | 4 | 0 | 2 | 1 | 0 |", s)
        self.assertIn("## 越界的改动", s)

    def test_rerun_gives_the_same_files(self):
        before = self.md("X1")
        r = run([PY, self.ROUTE, "9"], env=self.env)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(before, self.md("X1"))


# ── cp_tool.py on throwaway git repositories ───────────────────────────────


class GitFlowTest(unittest.TestCase):
    """ownership / format / markers / record / tag / schema-check against real git."""

    TOOL = os.path.join(HERE, "cp_tool.py")

    @classmethod
    def setUpClass(cls):
        d = cls.dir = scratch("git")
        cls.codeg, cls.coord = os.path.join(d, "codeg"), os.path.join(d, "coord")
        cls.sdk, cls.examples = os.path.join(d, "codeg-extension-sdk"), os.path.join(d, "codeg-extensions")
        cls.srn, cls.logs = os.path.join(d, "srn"), os.path.join(d, "logs")
        for repo in (cls.codeg, cls.coord, cls.sdk, cls.examples, cls.srn):
            os.makedirs(repo)
            git(repo, "init", "-q")
        # coord
        shutil.copy(os.path.join(TD, "route", "ownership.tsv"), os.path.join(cls.coord, "ownership.tsv"))
        shutil.copy(os.path.join(TD, "route", "tests.tsv"), os.path.join(cls.coord, "tests.tsv"))
        cls.coord_commit = commit_all(cls.coord, "tables")
        # codeg: base → ext/X1 (one owned file, one not, one marker) → merged with --no-ff
        schema = os.path.join(cls.codeg, "src-tauri/crates/codeg-extension/schema")
        write(os.path.join(schema, "manifest.schema.json"), '{"type": "object"}\n')
        write(os.path.join(cls.codeg, "src-tauri/crates/codeg-acp/src/acp/ext_launch.rs"), "pub fn a() {}\n")
        write(os.path.join(cls.codeg, "src/components/extensions/settings-form/index.test.tsx"),
              'it.todo("renders secret fields")\nit.todo("validates")\n')
        cls.base = commit_all(cls.codeg, "base")
        git(cls.codeg, "branch", "-m", "feat/extensions")
        git(cls.codeg, "checkout", "-q", "-b", "ext/X1")
        write(os.path.join(cls.codeg, "src-tauri/crates/codeg-acp/src/acp/ext_launch.rs"),
              "pub fn  a( ){}\n// NOT_IMPLEMENTED(X1)\n#[ignore = \"X1: pending\"]\nfn t() {}\n")
        write(os.path.join(cls.codeg, "src/lib/extensions/api.ts"), "export const a = 1\n")
        cls.x1_tip = commit_all(cls.codeg, "X1 work")
        git(cls.codeg, "checkout", "-q", "feat/extensions")
        git(cls.codeg, "merge", "-q", "--no-ff", "-m", "Merge ext/X1", "ext/X1")
        cls.merge = git(cls.codeg, "rev-parse", "HEAD")
        # sdk: the same schema, and this checkpoint's pack
        write(os.path.join(cls.sdk, "schema", "manifest.schema.json"), '{"type": "object"}\n')
        write(os.path.join(cls.sdk, "schema", "SOURCE.json"), json.dumps({"ref": "HEAD", "commit": cls.merge}) + "\n")
        write(os.path.join(cls.sdk, ".gitignore"), ".pack/\n")
        cls.sdk_commit = commit_all(cls.sdk, "sdk")
        write(os.path.join(cls.sdk, ".pack", "codeg-extension-cp9.tgz"), "pack bytes\n")
        cls.pack_sha = hashlib.sha256(b"pack bytes\n").hexdigest()
        # examples: main and a fixtures branch
        write(os.path.join(cls.examples, "README.md"), "examples\n")
        cls.ex_commit = commit_all(cls.examples, "examples")
        git(cls.examples, "branch", "fixtures/cp-9")
        write(os.path.join(cls.srn, "README.md"), "srn\n")
        cls.srn_commit = commit_all(cls.srn, "srn")
        cls.env = {"CODEG": cls.codeg, "COORD": cls.coord, "SDK": cls.sdk, "EXAMPLES": cls.examples,
                   "SRN": cls.srn, "DOCS": os.path.join(d, "no-docs"), "CP_LOGS": cls.logs,
                   "EXT_BASE": cls.base, "EXT_BRANCH": "feat/extensions"}

    def tool(self, *args):
        return run([PY, self.TOOL, *args], env=self.env)

    def test_1_ownership_finds_the_merge_base(self):
        r = self.tool("ownership", "--cp", "9")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(f"X1  分支 ext/X1  基点 {self.base[:12]}（合并提交 {self.merge[:12]} 的第一父提交）", r.stdout)
        self.assertIn("src/lib/extensions/api.ts → 归 INT", r.stdout)
        self.assertNotIn("ext_launch.rs →", r.stdout)
        rows = read(os.path.join(self.logs, "CP-9", "prepare", "ownership.tsv")).splitlines()[1:]
        self.assertEqual([x.split("\t")[:4] for x in rows], [["X1", "codeg", "src/lib/extensions/api.ts", "INT"]])
        r = self.tool("ownership", "--cp", "9", "--streams", f"X1@{self.base}", "--dry-run")
        self.assertIn(f"指定的 {self.base}", r.stdout)
        lst = os.path.join(self.dir, "w0-files.txt")
        write(lst, "# K0a-1's files\nsrc-tauri/crates/codeg-extension/src/grants.rs\nsrc-tauri/src/lib.rs\n")
        r = self.tool("ownership", "--cp", "0", "--files-from", lst, "--stream", "K0a-1", "--dry-run")
        self.assertIn("src-tauri/src/lib.rs → 归 K0b-root", r.stdout)
        self.assertNotIn("grants.rs →", r.stdout)

    def test_2_format_reports_without_changing(self):
        target = os.path.join(self.codeg, "src-tauri/crates/codeg-acp/src/acp/ext_launch.rs")
        before = read(target)
        r = self.tool("format", "--cp", "9", "--streams", "X1", "--dry-run")
        self.assertIn("rustfmt --check --edition 2021 src-tauri/crates/codeg-acp/src/acp/ext_launch.rs", r.stdout)
        if shutil.which("rustfmt"):
            r = self.tool("format", "--cp", "9", "--streams", "X1")
            self.assertEqual(r.returncode, 1)
            tsv = read(os.path.join(self.logs, "CP-9", "prepare", "format.tsv"))
            self.assertIn("rustfmt\tcodeg\tsrc-tauri/crates/codeg-acp/src/acp/ext_launch.rs\tdiff at line 1", tsv)
            self.assertIn("prettier\tcodeg\tsrc/lib/extensions/api.ts\terror: 没有 node_modules/.bin/prettier", tsv)
        self.assertEqual(before, read(target))

    def test_3_markers(self):
        r = self.tool("markers", "--cp", "9")
        self.assertEqual(r.returncode, 0, r.stderr)
        rows = {x.split("\t")[0]: x.split("\t")[1:] for x in
                read(os.path.join(self.logs, "CP-9", "prepare", "markers.tsv")).splitlines()[1:]}
        self.assertEqual(rows["X1"], ["1", "1", "0", "2"])
        self.assertEqual(rows["U4"], ["0", "0", "2", "2"])

    def test_4_record_and_tag(self):
        r = self.tool("record", "--cp", "9", "--dry-run")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("# CP-9 检查点记录", r.stdout)
        self.assertFalse(os.path.exists(os.path.join(self.coord, "checkpoints", "CP-9.json")))
        r = self.tool("record", "--cp", "9")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        rec = json.loads(read(os.path.join(self.coord, "checkpoints", "CP-9.json")))
        self.assertEqual(rec["repos"]["codeg"]["commit"], self.merge)
        self.assertEqual(rec["repos"]["sdk"]["commit"], self.sdk_commit)
        self.assertEqual(rec["repos"]["sdk"]["pack"]["sha256"], self.pack_sha)
        self.assertEqual(rec["repos"]["examples"]["commit"], self.ex_commit)
        self.assertEqual(rec["repos"]["examples"]["fixture_commit"], self.ex_commit)
        self.assertEqual(rec["repos"]["srn"]["commit"], self.srn_commit)
        self.assertIsNone(rec["repos"]["docs"])
        self.assertEqual(rec["repos"]["coord"]["commit"], self.coord_commit)
        self.assertEqual([(s["code"], s["base"], s["tip"]) for s in rec["streams"]],
                         [("X1", self.base, self.x1_tip)])
        md = read(os.path.join(self.coord, "checkpoints", "CP-9.md"))
        self.assertIn(self.pack_sha, md)
        self.assertIn("（就是这次的 codeg 提交）", md)
        self.assertIn(f"| 示例（源码） | `{self.examples}` | main | `{self.ex_commit}` | `cp/9/src` |", md)
        self.assertIn(f"| 示例（测试分支） | `{self.examples}` | fixtures/cp-9 | `{self.ex_commit}` | `cp/9/fixture` |", md)
        self.assertIn(f"| codeg（集成分支） | `{self.codeg}` | feat/extensions | `{self.merge}` | `cp/9` |", md)
        self.assertIn("| X1 | 1 | 1 | 0 | 2 |", md)  # remaining markers
        r = self.tool("tag", "--cp", "9")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(git(self.codeg, "rev-parse", "cp/9^{commit}"), self.merge)
        self.assertEqual(git(self.examples, "rev-parse", "cp/9/src^{commit}"), self.ex_commit)
        self.assertEqual(git(self.examples, "rev-parse", "cp/9/fixture^{commit}"), self.ex_commit)
        self.assertEqual(git(self.coord, "rev-parse", "cp/9^{commit}"), self.coord_commit)
        r = self.tool("tag", "--cp", "9")
        self.assertEqual(r.returncode, 0)
        self.assertIn("已经指向", r.stdout)
        git(self.srn, "tag", "-f", "cp/9", "HEAD")
        write(os.path.join(self.srn, "x"), "x\n")
        commit_all(self.srn, "move")
        git(self.srn, "tag", "-f", "cp/9", "HEAD")
        r = self.tool("tag", "--cp", "9")
        self.assertEqual(r.returncode, 1)
        self.assertIn("已存在", r.stdout)
        r = self.tool("record-field", "9", "repos.sdk.pack.sha256")
        self.assertEqual(r.stdout.strip(), self.pack_sha)
        r = self.tool("cp-at-head", "--repo-dir", self.codeg)
        self.assertEqual(r.stdout.strip(), "9")

    def test_5_record_refuses_dirty_tables(self):
        write(os.path.join(self.coord, "tests.tsv"), read(os.path.join(self.coord, "tests.tsv")) + "codeg\tvitest\tnew\tU1\n")
        try:
            r = self.tool("record", "--cp", "10", "--dry-run")
            self.assertEqual(r.returncode, 1)
            self.assertIn("tests.tsv 有未提交的改动", r.stdout)
        finally:
            git(self.coord, "checkout", "--", "tests.tsv")
        write(os.path.join(self.coord, "ownership-new.tsv"), "x\n")  # unrelated untracked file: fine
        git(self.coord, "rm", "-q", "--cached", "tests.tsv")
        try:
            r = self.tool("record", "--cp", "10", "--dry-run")
            self.assertEqual(r.returncode, 1)
            self.assertIn("tests.tsv 有未提交的改动", r.stdout)
        finally:
            git(self.coord, "add", "tests.tsv")
            os.unlink(os.path.join(self.coord, "ownership-new.tsv"))
        r = self.tool("record", "--cp", "10", "--dry-run")
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_6_schema_check(self):
        r = self.tool("schema-check")
        self.assertEqual(r.returncode, 0, r.stdout)
        path = os.path.join(self.sdk, "schema", "manifest.schema.json")
        old = read(path)
        write(path, '{"type": "array"}\n')
        try:
            r = self.tool("schema-check")
            self.assertEqual(r.returncode, 1)
            self.assertIn("manifest.schema.json 和 codeg", r.stdout)
        finally:
            write(path, old)


# ── the shell scripts ──────────────────────────────────────────────────────


class ShellTest(unittest.TestCase):
    CHECKPOINT = os.path.join(HERE, "checkpoint.sh")
    PREPARE = os.path.join(HERE, "cp-prepare.sh")

    @classmethod
    def setUpClass(cls):
        d = scratch("shell")
        coord = os.path.join(d, "coord")
        os.makedirs(coord)
        shutil.copy(os.path.join(TD, "route", "ownership.tsv"), os.path.join(coord, "ownership.tsv"))
        cls.files = os.path.join(d, "files.txt")
        write(cls.files, "src/i18n/extensions/F0.json\nsrc-tauri/src/lib.rs\n")
        cls.env = {"COORD": coord, "CP_LOGS": os.path.join(d, "logs"), "SDK": os.path.join(d, "none-sdk"),
                   "EXAMPLES": os.path.join(d, "none-examples"), "SRN": os.path.join(d, "none-srn"),
                   "DOCS": os.path.join(d, "none-docs"), "CODEG": CODEG_REAL}
        cls.logs = cls.env["CP_LOGS"]

    def sh(self, *args):
        return run([BASH, *args], env=self.env)

    def test_syntax(self):
        for name in ("common.sh", "checkpoint.sh", "cp-prepare.sh"):
            r = run([BASH, "-n", os.path.join(HERE, name)])
            self.assertEqual(r.returncode, 0, name + r.stderr)

    def test_checkpoint_full_dry_run(self):
        r = self.sh(self.CHECKPOINT, "full", "--cp", "77", "--dry-run")
        self.assertEqual(r.returncode, 0, r.stderr)
        out = r.stdout
        for expected in [
            "cargo check --message-format=json --workspace --all-targets --features codeg/test-utils,codeg-history/test-utils,codeg-extension/test-utils",
            "cargo check --message-format=json -p codeg -p codeg-core -p codeg-acp -p codeg-work -p codeg-harness -p codeg-personal-agent -p codeg-extension --no-default-features --features codeg/server-bin,codeg/test-utils,codeg-extension/test-utils --all-targets",
            "cargo clippy --message-format=json --workspace --all-targets --features codeg/test-utils,codeg-history/test-utils,codeg-extension/test-utils -- -D warnings",
            "--no-default-features --features codeg/server-bin,codeg/test-utils,codeg-extension/test-utils --all-targets -- -D warnings",
            "cargo test --message-format=json -p codeg -p codeg-core -p codeg-acp -p codeg-work -p codeg-harness -p codeg-personal-agent -p codeg-extension --features codeg/test-utils,codeg-extension/test-utils --no-fail-fast",
            "-p codeg-extension --no-default-features --features codeg/server-bin --lib --bins --no-fail-fast",
            "-p codeg-extension --no-default-features --features codeg/server-bin,codeg/test-utils,codeg-extension/test-utils --tests --no-fail-fast",
            "cargo test --message-format=json --workspace --exclude codeg --exclude codeg-core --exclude codeg-acp --exclude codeg-work --exclude codeg-harness --exclude codeg-personal-agent --features codeg-history/test-utils --no-fail-fast",
            "cargo update --workspace",
            "bash scripts/check-crate-boundaries.sh",
            "scripts/check_tracing_targets.py",
            "node_modules/.bin/tsc --noEmit --pretty false -p tsconfig.json",
            "pnpm lint .",
            "pnpm test --reporter=default --reporter=json --outputFile=",
            "（跳过：仓库不存在",
            "rm -rf",
            "debug/incremental",
        ]:
            self.assertIn(expected, out)
        self.assertNotIn("export_schema", out)
        self.assertFalse(os.path.exists(self.logs))  # a dry run creates nothing

    def test_checkpoint_selections(self):
        r = self.sh(self.CHECKPOINT, "--only", "schema", "--cp", "77", "-n")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("cargo run --message-format=json -p codeg-extension --example export_schema", r.stdout)
        r = self.sh(self.CHECKPOINT, "quick", "--from", "tsc", "--cp", "77", "-n")
        self.assertIn("步骤：tsc lint sdk-typecheck examples-typecheck srn-typecheck", r.stdout)
        self.assertNotIn("cargo check", r.stdout)
        r = self.sh(self.CHECKPOINT, "--only", "nope", "--cp", "77", "-n")
        self.assertEqual(r.returncode, 2)
        r = self.sh(self.CHECKPOINT, "bogus")
        self.assertEqual(r.returncode, 2)
        r = self.sh(self.CHECKPOINT, "--list")
        self.assertIn("schema-check", r.stdout.split())
        env = dict(self.env, EXT_CP_JOBS="4")
        r = run([BASH, self.CHECKPOINT, "--only", "check-desktop", "--cp", "77", "-n"], env=env)
        self.assertIn("cargo check --message-format=json -j 4 --workspace", r.stdout)

    def test_prepare_dry_run(self):
        r = self.sh(self.PREPARE, "0", "--dry-run", "--step", "ownership,i18n,tag",
                    "--files-from", self.files, "--stream", "F0")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("src-tauri/src/lib.rs → 归 K0b-root", r.stdout)
        self.assertNotIn("F0.json →", r.stdout)
        self.assertIn("chore(extensions): merge i18n fragments for CP-0", r.stdout)
        self.assertIn("按 CP-0.json 打标签", r.stdout)
        self.assertFalse(os.path.exists(self.logs))
        r = self.sh(self.PREPARE, "0", "--dry-run", "--step", "nope")
        self.assertEqual(r.returncode, 2)
        r = self.sh(self.PREPARE, "x1")
        self.assertEqual(r.returncode, 2)


    def test_prepare_examples_dry_run_prints_the_index_rewrite(self):
        d = scratch("shell-examples")
        ex = os.path.join(d, "codeg-extensions")
        os.makedirs(ex)
        git(ex, "init", "-q")
        write(os.path.join(ex, "package.json"),
              '{"name": "x", "private": true, "devDependencies": {"@spacering-net/codeg-extension": "0.1.0"}}\n')
        write(os.path.join(ex, "index.json"),
              '{"format": 1, "extensions": [{"id": "codeg.jira", "versions": '
              '[{"version": "0.1.0", "source": {"github": "o/r/jira/dist#fixtures/cp-1"}}]}]}\n')
        commit_all(ex, "examples")
        env = dict(self.env, EXAMPLES=ex, SDK=os.path.join(d, "sdk"))
        r = run([BASH, self.PREPARE, "4", "--dry-run", "--step", "examples"], env=env)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("index.json 改指 #fixtures/cp-4", r.stdout)
        self.assertIn("codeg.jira 0.1.0：o/r/jira/dist#fixtures/cp-1 → o/r/jira/dist#fixtures/cp-4", r.stdout)
        # Nothing changed: no branch, the file as it was.
        self.assertEqual(git(ex, "branch", "--list", "fixtures/*"), "")
        self.assertIn("#fixtures/cp-1", read(os.path.join(ex, "index.json")))


FAKE_CARGO = r'''#!/usr/bin/env python3
# A stand-in for cargo: prints what the real one would and exits like it.
import json, sys
args = sys.argv[1:]
sub = args[0]
def msg(level, text, file, line):
    rendered = f"{level}: {text}\n --> {file}:{line}:5\n\n"
    print(json.dumps({"reason": "compiler-message", "package_id": "path+file:///x/src-tauri#codeg@0.52.0",
        "manifest_path": "/x/src-tauri/Cargo.toml", "target": {"kind": ["lib"], "name": "codeg_lib", "src_path": "/x/src-tauri/src/lib.rs"},
        "message": {"$message_type": "diagnostic", "message": text, "code": None, "level": level,
                    "spans": [{"file_name": file, "line_start": line, "line_end": line, "column_start": 5,
                               "column_end": 6, "is_primary": True, "expansion": None}],
                    "children": [], "rendered": rendered}}), flush=True)
if sub == "update":
    print("    Locking 1 package to latest compatible version", file=sys.stderr)
    sys.exit(0)
if sub in ("check", "clippy") and "--workspace" in args:
    print("    Checking codeg v0.52.0", file=sys.stderr, flush=True)
    msg("error", "cannot find value `x` in this scope", "src/extensions/events.rs", 7)
    print(json.dumps({"reason": "build-finished", "success": False}))
    print("error: could not compile `codeg` (lib) due to 1 previous error", file=sys.stderr)
    sys.exit(101)
if sub in ("check", "clippy"):
    msg("warning", "unused variable: `y`", "src/extensions/frame.rs", 3)
    print(json.dumps({"reason": "build-finished", "success": True}))
    sys.exit(0)
if sub == "test" and "--lib" in args:
    print(json.dumps({"reason": "build-finished", "success": True}), flush=True)
    print("     Running unittests src/lib.rs (target/debug/deps/codeg_lib-0123456789abcdef)", file=sys.stderr, flush=True)
    print("\nrunning 1 test\ntest extensions::frame::tests::fetches_html ... FAILED\n\nfailures:\n\n"
          "---- extensions::frame::tests::fetches_html stdout ----\n\n"
          "thread 'extensions::frame::tests::fetches_html' (77) panicked at src/extensions/frame.rs:40:9:\nno html\n\n\n"
          "failures:\n    extensions::frame::tests::fetches_html\n\n"
          "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n", flush=True)
    print("error: test failed, to rerun pass `-p codeg --lib`", file=sys.stderr)
    sys.exit(101)
if sub == "test":
    print(json.dumps({"reason": "build-finished", "success": True}))
    sys.exit(0)
sys.exit(3)
'''

FAKE_PNPM = r'''#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
if args[:1] == ["install"]:
    print("Lockfile is up to date, resolution step is skipped")
    sys.exit(0)
if args[:1] == ["lint"]:
    print("\n/FAKE/src/components/extensions/frame/index.tsx\n  3:10  error  'x' is defined but never used  no-unused-vars\n\n✖ 1 problem (1 error, 0 warnings)")
    sys.exit(1)
if args[:1] == ["test"]:
    out = [a.split("=", 1)[1] for a in args if a.startswith("--outputFile=")][0]
    with open(out, "w") as f:
        json.dump({"testResults": [{"name": "/FAKE/src/stores/extensions-store.test.ts", "status": "failed",
                   "assertionResults": [{"ancestorTitles": [], "title": "applies deltas in seq order",
                                         "fullName": "applies deltas in seq order", "status": "failed",
                                         "failureMessages": ["boom"]}]}]}, f)
    print(" FAIL  src/stores/extensions-store.test.ts")
    sys.exit(1)
if args[:1] == ["run"]:
    print(f"ran {args[1]}")
    sys.exit(0)
sys.exit(3)
'''


class CheckpointRunTest(unittest.TestCase):
    """checkpoint.sh for real, with fake cargo, pnpm and tsc first on PATH."""

    CHECKPOINT = os.path.join(HERE, "checkpoint.sh")

    @classmethod
    def setUpClass(cls):
        d = cls.dir = scratch("cprun")
        cls.codeg = os.path.join(d, "codeg")
        bin_dir = os.path.join(d, "bin")
        for name, body in (("cargo", FAKE_CARGO), ("pnpm", FAKE_PNPM)):
            write(os.path.join(bin_dir, name), body)
            os.chmod(os.path.join(bin_dir, name), 0o755)
        os.makedirs(cls.codeg)
        git(cls.codeg, "init", "-q")
        tsc = os.path.join(cls.codeg, "node_modules", ".bin", "tsc")
        write(tsc, "#!/bin/sh\necho \"src/lib/extensions/api.ts(4,1): error TS2304: Cannot find name 'x'.\"\nexit 2\n")
        os.chmod(tsc, 0o755)
        write(os.path.join(cls.codeg, "pnpm-lock.yaml"), "lockfileVersion: '9.0'\n")
        write(os.path.join(cls.codeg, ".gitignore"), "node_modules\nout/\nsrc-tauri/target/\n")
        write(os.path.join(cls.codeg, "src-tauri/scripts/check-crate-boundaries.sh"), "echo 'codeg-base: ok'\n")
        write(os.path.join(cls.codeg, "src-tauri/scripts/check_tracing_targets.py"), "print('tracing targets: 0 files checked, all explicit')\n")
        commit_all(cls.codeg, "fake codeg")
        os.makedirs(os.path.join(cls.codeg, "src-tauri", "target", "debug", "incremental", "x"))
        srn = os.path.join(d, "srn")
        write(os.path.join(srn, "package.json"), '{"scripts": {"check": "tsc", "test": "node --test"}}\n')
        write(os.path.join(srn, "pnpm-lock.yaml"), "lockfileVersion: '9.0'\n")
        cls.logs = os.path.join(d, "logs")
        cls.env = {"CODEG": cls.codeg, "COORD": os.path.join(d, "coord"), "CP_LOGS": cls.logs,
                   "SDK": os.path.join(d, "none"), "EXAMPLES": os.path.join(d, "none"), "SRN": srn,
                   "DOCS": os.path.join(d, "none"), "PATH": bin_dir + os.pathsep + os.environ["PATH"]}
        cls.result = run([BASH, cls.CHECKPOINT, "full", "--cp", "9"], env=cls.env)
        cls.cp_dir = os.path.join(cls.logs, "CP-9")

    def summary(self) -> dict:
        rows = read(os.path.join(self.cp_dir, "summary.tsv")).splitlines()[1:]
        return {r.split("\t")[0]: r.split("\t")[1] for r in rows}

    def test_statuses_and_exit_code(self):
        self.assertEqual(self.result.returncode, 1, self.result.stdout + self.result.stderr)
        s = self.summary()
        expect = {
            "check-desktop": "fail", "check-server": "pass",
            "clippy-desktop": "skip", "test-desktop": "skip", "test-crates": "skip",  # check-desktop failed
            "clippy-server": "pass", "test-server": "fail", "test-server-integration": "pass",
            "boundaries": "pass", "tracing": "pass", "tsc": "fail", "lint": "fail", "vitest": "fail",
            "sdk-typecheck": "skip", "examples-typecheck": "skip", "srn-typecheck": "pass",
            "sdk-test": "skip", "examples-test": "skip", "srn-test": "pass",
            "schema-check": "fail",  # codeg has no committed schema/ yet
            "fixtures": "skip",  # no scripts/ext-fixtures in the sample worktree
        }
        self.assertEqual(s, expect)
        self.assertIn("下一步：python3", self.result.stdout)

    def test_logs(self):
        log = read(os.path.join(self.cp_dir, "check-desktop.log"))
        self.assertIn("error: cannot find value `x` in this scope\n --> src/extensions/events.rs:7:5", log)
        self.assertIn("error: could not compile `codeg`", log)
        self.assertIn("##[cp] fail check-desktop", log)
        self.assertIn('"reason": "compiler-message"', read(os.path.join(self.cp_dir, "check-desktop.json")))
        self.assertIn("跳过：check-desktop 失败", read(os.path.join(self.cp_dir, "clippy-desktop.log")))
        self.assertIn("pnpm install --frozen-lockfile", read(os.path.join(self.cp_dir, "tsc.log")))
        self.assertTrue(os.path.isfile(os.path.join(self.cp_dir, "vitest.json")))
        self.assertIn("pnpm run check", read(os.path.join(self.cp_dir, "srn-typecheck.log")))
        self.assertFalse(os.path.exists(os.path.join(self.codeg, "src-tauri", "target", "debug", "incremental")))
        self.assertTrue(os.path.isfile(os.path.join(self.codeg, "out", "index.html")))
        self.assertEqual([n for n in os.listdir(self.cp_dir) if n.startswith(".")], [])

    def test_route_errors_reads_the_run(self):
        own = os.path.join(TD, "route", "ownership.tsv")
        tests = os.path.join(TD, "route", "tests.tsv")
        out = os.path.join(self.dir, "routed")
        r = run([PY, os.path.join(HERE, "route-errors.py"), "9", "--ownership", own, "--tests", tests,
                 "--out", out], env=self.env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("cannot find value `x`", read(os.path.join(out, "EV.md")))
        fr = read(os.path.join(out, "FR.md"))
        self.assertIn("fetches_html", fr)
        self.assertIn("步骤：test-server　", fr)
        self.assertIn("unused variable", fr)
        self.assertIn("applies deltas in seq order", read(os.path.join(out, "U2.md")))
        self.assertIn("TS2304", read(os.path.join(out, "INT.md")))

    def test_rerun_one_step_keeps_the_rest(self):
        r = run([BASH, self.CHECKPOINT, "--only", "tracing", "--cp", "9"], env=self.env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("失败（上次）", r.stdout)
        self.assertEqual(self.summary()["check-desktop"], "fail")

    def test_lock_refuses_a_second_run(self):
        import fcntl
        os.makedirs(self.logs, exist_ok=True)
        with open(os.path.join(self.logs, ".lock"), "a") as f:
            fcntl.flock(f.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            r = run([BASH, self.CHECKPOINT, "--only", "tracing", "--cp", "9"], env=self.env)
        self.assertEqual(r.returncode, 2)
        self.assertIn("另一个检查点正在跑", r.stderr)


def tearDownModule():
    if not os.environ.get("EXT_SELFTEST_KEEP"):
        shutil.rmtree(SCRATCH, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
