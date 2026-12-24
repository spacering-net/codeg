#!/usr/bin/env node
//
// Prepare Tauri sidecars before `tauri build` / `tauri dev` consume them.
//
// What it does:
//   1. Resolves the target triple — `--target <triple>` arg, or
//      `TAURI_TARGET_TRIPLE` env, or the host's `rustc -vV` host triple.
//   2. Runs one `cargo build --release -p codeg-mcp -p codeg-computer-helper
//      -p codeg-cli` for that triple from `src-tauri/`: each sidecar is a
//      workspace package of its own under `src-tauri/apps/`.
//   3. Copies each produced binary to
//      `src-tauri/binaries/<bin>-<triple>{.exe}` so Tauri's externalBin
//      bundler picks it up under its bare name at install time.
//   4. For a macOS target, also wraps the helper in an app of its own,
//      `src-tauri/binaries/codeg-computer-helper.app`, which the bundle
//      carries as `Contents/Helpers/codeg-computer-helper.app` (see
//      `tauri.macos.conf.json`). macOS charges an executable's permissions to
//      the app bundle it sits in: a helper beside codeg in `Contents/MacOS/`
//      would hold codeg's — every agent's shell's — and none of its own.
//   5. Only when asked, stages the speech engine: `--speech` builds it here
//      (`build-speech.mjs`; needs cmake and a C++ compiler, on Linux and
//      Windows x64 the Vulkan SDK too), `--speech-from <dir>` takes what
//      `speech.yml` built. It goes to `binaries/codeg-speech-<triple>{.exe}`
//      where it is one file (macOS, Windows on ARM), a sidecar like the
//      others, and to the directory `binaries/codeg-speech/` where it comes
//      with libraries (Linux, Windows x64), a bundle resource. Without either
//      flag what is staged stays as it is, and a codeg without an engine says
//      so; `build.rs` keeps the empty places Tauri insists on.
//
// `codeg-computer-helper` takes its trust anchors from the environment at
// compile time (`CODEG_COMPUTER_PEER_REQUIREMENT`): the release workflow sets
// it for the macOS builds, and a local build without it is a development
// helper that says so. Nothing here sets or defaults it.
//
// Why a separate script (not inline in beforeBuildCommand / GitHub Actions):
//   - Cross-compile in release.yml passes `--target <triple>` so we honour
//     the matrix triple rather than rebuilding for the host.
//   - Local `pnpm tauri dev` / `pnpm tauri build` invoke it without args and
//     get a host-triple build, so the externalBin lookup still finds a file.
//   - Skippable: set `CODEG_SKIP_SIDECAR=1` when iterating on the frontend
//     and you don't care about delegation or computer use: a development
//     codeg refuses a computer helper built from other sources than its own,
//     so after a change under `src-tauri/apps/codeg-computer-helper/` or
//     `src-tauri/crates/codeg-protocol/src/computer/` run this script once
//     (it is what rebuilds the helper) and restart `pnpm tauri dev`.
//
// Intentionally Node-only (no shell): runs identically on macOS, Linux,
// Windows GitHub runners.

import { execFileSync } from "node:child_process"
import {
  existsSync,
  copyFileSync,
  mkdirSync,
  chmodSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import { dirname, isAbsolute, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"
import process from "node:process"

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url))
const SRC_TAURI = resolve(SCRIPT_DIR, "..")
const BINARIES_DIR = join(SRC_TAURI, "binaries")
// Every sidecar in `bundle.externalBin`, in the order they are built. Each is
// the binary of the workspace package of the same name (`src-tauri/apps/`).
// (On macOS the helper is bundled as an app instead; see `stageHelperApp`.)
const BIN_NAMES = ["codeg-mcp", "codeg-computer-helper", "codeg-cli"]
const HELPER = "codeg-computer-helper"
const HELPER_APP = join(BINARIES_DIR, `${HELPER}.app`)
const SPEECH = "codeg-speech"

function log(msg) {
  console.log(`[prepare-sidecars] ${msg}`)
}

function die(msg) {
  console.error(`[prepare-sidecars][ERROR] ${msg}`)
  process.exit(1)
}

function parseArgs(argv) {
  const args = { target: null, speech: false, speechFrom: null }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === "--target" && argv[i + 1]) {
      args.target = argv[++i]
    } else if (a.startsWith("--target=")) {
      args.target = a.slice("--target=".length)
    } else if (a === "--speech") {
      args.speech = true
    } else if (a === "--speech-from" && argv[i + 1]) {
      args.speechFrom = resolve(argv[++i])
    }
  }
  return args
}

function resolveHostTriple() {
  try {
    const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" })
    const line = out.split(/\r?\n/).find((l) => l.startsWith("host:"))
    if (!line) throw new Error("rustc -vV missing host: line")
    return line.replace(/^host:\s*/, "").trim()
  } catch (e) {
    die(`cannot determine host triple via rustc -vV: ${e.message}`)
  }
}

function resolveCargoTargetDirectory() {
  try {
    const metadata = JSON.parse(
      execFileSync(
        "cargo",
        ["metadata", "--no-deps", "--format-version", "1"],
        {
          cwd: SRC_TAURI,
          encoding: "utf8",
        }
      )
    )
    if (
      typeof metadata?.target_directory !== "string" ||
      !isAbsolute(metadata.target_directory)
    ) {
      throw new Error(
        "cargo metadata did not return an absolute target_directory"
      )
    }
    return metadata.target_directory
  } catch (e) {
    die(`cannot determine Cargo output directory: ${e.message}`)
  }
}

// The helper as an app: its Info.plist (identifier `app.codeg.computer-helper`,
// no Dock icon), its executable, codeg's icon. Sealed ad hoc, so a bundle
// signed around it accepts it; release.yml signs it again with the Developer
// ID before `tauri build`.
function stageHelperApp(built) {
  const version = JSON.parse(
    readFileSync(join(SRC_TAURI, "tauri.conf.json"), "utf8")
  ).version
  const plist = readFileSync(
    join(SRC_TAURI, "macos", `${HELPER}.plist`),
    "utf8"
  ).replaceAll("{{version}}", version)
  rmSync(HELPER_APP, { recursive: true, force: true })
  const contents = join(HELPER_APP, "Contents")
  mkdirSync(join(contents, "MacOS"), { recursive: true })
  mkdirSync(join(contents, "Resources"), { recursive: true })
  writeFileSync(join(contents, "Info.plist"), plist)
  const exe = join(contents, "MacOS", HELPER)
  copyFileSync(built, exe)
  chmodSync(exe, 0o755)
  copyFileSync(
    join(SRC_TAURI, "icons", "icon.icns"),
    join(contents, "Resources", "icon.icns")
  )
  if (process.platform === "darwin") {
    execFileSync("codesign", ["--force", "--sign", "-", HELPER_APP], {
      stdio: "inherit",
    })
  } else {
    log(`not on macOS: ${HELPER_APP} is left unsigned`)
  }
  log(`helper app staged at ${HELPER_APP}`)
}

// Said here because cargo buries it in a page of build-script output.
function requireCmake() {
  try {
    execFileSync(process.env.CMAKE || "cmake", ["--version"], {
      stdio: "ignore",
    })
  } catch {
    const install =
      {
        darwin: "brew install cmake",
        win32: "winget install Kitware.CMake",
      }[process.platform] ?? "your package manager, e.g. apt install cmake"
    die(
      `the speech engine needs cmake, which was not found. Install: ${install}`
    )
  }
}

// Put a built engine where the bundle takes it from.
function stageSpeech(from, target, ext) {
  const program = `${SPEECH}${ext}`
  if (!existsSync(join(from, program))) die(`no ${program} in ${from}`)
  mkdirSync(BINARIES_DIR, { recursive: true })
  let staged
  if (target.includes("linux") || target === "x86_64-pc-windows-msvc") {
    // Replaced whole: an older build's library left among these would be
    // loaded with them.
    const dir = join(BINARIES_DIR, SPEECH)
    rmSync(dir, { recursive: true, force: true })
    mkdirSync(dir)
    for (const name of readdirSync(from)) {
      copyFileSync(join(from, name), join(dir, name))
    }
    staged = join(dir, program)
  } else {
    staged = join(BINARIES_DIR, `${SPEECH}-${target}${ext}`)
    copyFileSync(join(from, program), staged)
  }
  // A workflow artifact comes without its modes.
  if (!ext) chmodSync(staged, 0o755)
  log(`speech engine staged at ${staged}`)
}

async function main() {
  if (process.env.CODEG_SKIP_SIDECAR === "1") {
    log("CODEG_SKIP_SIDECAR=1 — skipping sidecar preparation")
    log(
      "computer use refuses a helper older than its sources " +
        "(src-tauri/apps/codeg-computer-helper/); " +
        "run `pnpm tauri:prepare-sidecars` after changing it"
    )
    return
  }

  const {
    target: cliTarget,
    speech,
    speechFrom,
  } = parseArgs(process.argv.slice(2))
  const target =
    cliTarget || process.env.TAURI_TARGET_TRIPLE || resolveHostTriple()
  const isWindows = target.includes("windows")
  const ext = isWindows ? ".exe" : ""

  log(`target triple: ${target}`)
  log(`building ${BIN_NAMES.join(", ")} (--release)`)

  // cargo build needs to run from src-tauri so it resolves the workspace
  // manifest and shares the swatinem/rust-cache key with other cargo
  // invocations. The sidecar packages do not depend on the app's package, so
  // none of the Tauri runtime deps (Linux WebKit / Windows WebView2) is built
  // and they cross-compile cleanly. One cargo invocation for all three, so
  // they share one dependency build; each package's default features are what
  // its binary needs (the helper's executor is its default `exec`).
  execFileSync(
    "cargo",
    [
      "build",
      "--release",
      ...BIN_NAMES.flatMap((name) => ["-p", name]),
      "--target",
      target,
    ],
    { stdio: "inherit", cwd: SRC_TAURI }
  )

  // Cargo resolves CARGO_TARGET_DIR and build.target-dir (including relative
  // configuration paths). The binaries need not live under src-tauri/target.
  const targetDirectory = resolveCargoTargetDirectory()
  mkdirSync(BINARIES_DIR, { recursive: true })
  for (const name of BIN_NAMES) {
    const built = join(targetDirectory, target, "release", `${name}${ext}`)
    if (!existsSync(built)) {
      die(`expected ${built} after cargo build, but it does not exist`)
    }
    const dest = join(BINARIES_DIR, `${name}-${target}${ext}`)
    copyFileSync(built, dest)
    if (!isWindows) {
      // copyFileSync preserves modes on POSIX, but be explicit for tarball
      // sources that may strip the +x bit.
      chmodSync(dest, 0o755)
    }
    log(`sidecar staged at ${dest}`)
    if (name === HELPER && target.includes("apple-darwin")) {
      stageHelperApp(built)
    }
  }

  if (speechFrom) {
    stageSpeech(speechFrom, target, ext)
  } else if (speech) {
    requireCmake()
    const { buildSpeech } = await import("./build-speech.mjs")
    const out = join(SRC_TAURI, "target", "speech", "dist")
    buildSpeech({ target, out })
    stageSpeech(out, target, ext)
  }
}

await main()
