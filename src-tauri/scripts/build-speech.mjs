#!/usr/bin/env node
//
// Build `codeg-speech` with its engine and gather what ships of it.
//
//   node build-speech.mjs [--target <triple>] [--out <dir>] [--no-vulkan]
//   node build-speech.mjs --cache-key
//
// `--out` (default `target/speech/dist`) gets the program and, on Linux and
// Windows x64, the libraries it loads from its own directory. macOS and
// Windows on ARM get one file. `--no-vulkan` leaves the GPU backend, and the
// Vulkan SDK it needs, out of a Linux or Windows x64 build.
//
// `--cache-key` prints a hash of everything the result is made from:
// speech.yml builds again only when it changes, not with every release.
//
// Needs cmake and a C++ compiler; for Vulkan also its SDK (glslc) and
// SPIRV-Headers. Node only, 18 or later: the Dockerfile runs it with
// Debian's.

import { execFileSync } from "node:child_process"
import { createHash } from "node:crypto"
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
} from "node:fs"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"
import process from "node:process"

const SRC_TAURI = resolve(dirname(fileURLToPath(import.meta.url)), "..")
const NAME = "codeg-speech"
// A target directory of its own. The desktop build puts the engine's
// *directory* at `target/<profile>/codeg-speech`, where cargo would put the
// program, and on Windows x64 this build's RUSTFLAGS differ from everyone
// else's, which would rebuild the shared one each way.
const TARGET_DIR = join(SRC_TAURI, "target", "speech")

function die(msg) {
  console.error(`[build-speech][ERROR] ${msg}`)
  process.exit(1)
}

function parseArgs(argv) {
  const args = { target: null, out: null, vulkan: true, cacheKey: false }
  for (let i = 0; i < argv.length; i++) {
    const [flag, inline] = argv[i].split(/=(.*)/s)
    const value = () => {
      const given = inline ?? argv[++i]
      if (!given) die(`${flag} needs a value`)
      return given
    }
    if (flag === "--target") args.target = value()
    else if (flag === "--out") args.out = resolve(value())
    else if (flag === "--no-vulkan") args.vulkan = false
    else if (flag === "--cache-key") args.cacheKey = true
    else die(`unknown argument ${argv[i]}`)
  }
  return args
}

function hostTriple() {
  const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" })
  return /^host: *(\S+)/m.exec(out)?.[1] ?? die("rustc -vV names no host")
}

/** Whether the program comes with libraries beside it (`Cargo.toml`). */
function hasLibraries(target) {
  return target.includes("linux") || target === "x86_64-pc-windows-msvc"
}

// ── The cache key ──

function filesUnder(dir) {
  return readdirSync(dir, { withFileTypes: true })
    .sort((a, b) => (a.name < b.name ? -1 : 1))
    .flatMap((entry) => {
      const path = join(dir, entry.name)
      return entry.isDirectory() ? filesUnder(path) : [path]
    })
}

/** The locked packages `root` is built from. Those of this workspace go by
 * name alone: their version changes with every release. */
export function lockedPackages(lock, root) {
  const packages = lock
    .split(/^\[\[package\]\]$/m)
    .slice(1)
    .map((block) => {
      const field = (name) =>
        new RegExp(`^${name} = "(.*)"$`, "m").exec(block)?.[1] ?? ""
      const list = /^dependencies = \[([^\]]*)\]/m.exec(block)?.[1] ?? ""
      return {
        name: field("name"),
        version: field("version"),
        source: field("source"),
        checksum: field("checksum"),
        // "name", or "name version" where the name alone is ambiguous.
        dependencies: [...list.matchAll(/"([^" ]+)(?: ([^" ]+))?[^"]*"/g)],
      }
    })
  const seen = new Set()
  const visit = (name, version) => {
    for (const found of packages) {
      if (found.name !== name || (version && found.version !== version)) {
        continue
      }
      if (seen.has(found)) continue
      seen.add(found)
      for (const [, name, version] of found.dependencies) visit(name, version)
    }
  }
  visit(root)
  if (seen.size === 0) die(`Cargo.lock has no ${root}`)
  return [...seen]
    .map(({ name, version, source, checksum }) =>
      source ? `${name} ${version} ${source} ${checksum}` : name
    )
    .sort()
}

function cacheKey() {
  const app = join(SRC_TAURI, "apps", NAME)
  const protocol = join(SRC_TAURI, "crates", "codeg-protocol")
  const files = [
    ...filesUnder(app).filter((path) => !path.includes("testdata")),
    join(protocol, "Cargo.toml"),
    join(protocol, "src", "speech.rs"),
    fileURLToPath(import.meta.url),
    join(SRC_TAURI, "..", ".cargo", "config.toml"),
    join(SRC_TAURI, "..", ".github", "workflows", "speech.yml"),
  ]
  const hash = createHash("sha256")
  for (const path of files) {
    hash.update(`${path.slice(SRC_TAURI.length)}\n`).update(readFileSync(path))
  }
  const lock = readFileSync(join(SRC_TAURI, "Cargo.lock"), "utf8")
  hash.update(lockedPackages(lock, NAME).join("\n"))
  return hash.digest("hex").slice(0, 24)
}

// ── The build ──

function build(target, vulkan) {
  const env = { ...process.env }
  if (target === "x86_64-pc-windows-msvc") {
    // `.cargo/config.toml` links the C runtime statically: right for one
    // file, but here each library would get a runtime, and a heap, of its
    // own. The environment replaces the configured flags.
    env.RUSTFLAGS =
      `${env.RUSTFLAGS ?? ""} -C target-feature=-crt-static`.trim()
  }
  if (target.includes("apple-darwin")) {
    // The oldest macOS the engine's C++ (std::filesystem) and, on Apple
    // Silicon, Rust itself run on; not whatever the build machine has.
    env.MACOSX_DEPLOYMENT_TARGET ??= target.startsWith("aarch64")
      ? "11.0"
      : "10.15"
  }
  if (!vulkan) {
    // Added after the crate's own settings, so it wins over its feature.
    env.TRANSCRIBE_CMAKE_ARGS =
      `${env.TRANSCRIBE_CMAKE_ARGS ?? ""} -DTRANSCRIBE_VULKAN=OFF`.trim()
  }
  execFileSync(
    "cargo",
    [
      "build",
      "--release",
      "--locked",
      "-p",
      NAME,
      "--features",
      "engine",
      "--target",
      target,
      "--target-dir",
      TARGET_DIR,
    ],
    { stdio: "inherit", cwd: SRC_TAURI, env }
  )
  return join(TARGET_DIR, target, "release")
}

/** Which of the libraries the app's build script gathered ship. On Linux it
 * holds a library under each of its names (`libx.so`, `.so.0`, `.so.0.1.2`),
 * every one a full copy: only the name the loader asks for goes along. */
export function shippedLibraries(names) {
  const versions = new Map()
  const shipped = []
  for (const name of names) {
    if (/^ggml.*\.dll$|^transcribe.*\.dll$/.test(name)) {
      shipped.push(name)
      continue
    }
    const [, base, version] = /^(lib.+?)\.so((?:\.\d+)*)$/.exec(name) ?? []
    if (!base) continue
    if (/^libggml-(?!base$)/.test(base)) {
      // A backend, opened by its plain name.
      if (!version) shipped.push(name)
    } else if (version) {
      // Asked for by its SONAME, the shortest of the versioned names.
      const known = versions.get(base)
      if (!known || name.length < known.length) versions.set(base, name)
    }
  }
  return [...shipped, ...versions.values()].sort()
}

/** The Visual C++ runtime, which the engine's libraries link and a fresh
 * Windows may lack: beside the program, where only it finds them. */
function vcRuntime() {
  const vswhere = join(
    process.env["ProgramFiles(x86)"] ?? "C:\\Program Files (x86)",
    "Microsoft Visual Studio",
    "Installer",
    "vswhere.exe"
  )
  const found = execFileSync(
    vswhere,
    [
      "-latest",
      "-products",
      "*",
      "-requires",
      "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
      "-property",
      "installationPath",
    ],
    { encoding: "utf8" }
  ).trim()
  if (!found) die("no Visual C++ build tools found")
  const vc = join(found, "VC")
  const version = readFileSync(
    join(vc, "Auxiliary", "Build", "Microsoft.VCRedistVersion.default.txt"),
    "utf8"
  ).trim()
  const redist = join(vc, "Redist", "MSVC", version, "x64")
  const crt = readdirSync(redist).find((name) =>
    /^Microsoft\.VC\d+\.CRT$/i.test(name)
  )
  if (!crt) die(`no Visual C++ runtime in ${redist}`)
  return filesUnder(join(redist, crt)).filter((path) => /\.dll$/i.test(path))
}

function gather(built, target, vulkan, out) {
  const windows = target.includes("windows")
  const program = `${NAME}${windows ? ".exe" : ""}`
  // Emptied first, so an older build leaves no library behind; but only what
  // an earlier run filled.
  if (existsSync(out) && readdirSync(out).length > 0) {
    if (!existsSync(join(out, program))) die(`${out} holds something else`)
    rmSync(out, { recursive: true })
  }
  mkdirSync(out, { recursive: true })
  copyFileSync(join(built, program), join(out, program))
  if (!windows) chmodSync(join(out, program), 0o755)

  if (hasLibraries(target)) {
    const libraries = join(built, `${NAME}-libs`)
    const names = shippedLibraries(readdirSync(libraries))
    const needed = ["transcribe", "ggml", "ggml-base", "ggml-cpu"]
    if (vulkan) needed.push("ggml-vulkan")
    for (const name of needed) {
      const pattern = new RegExp(
        `^(lib)?${name}${name === "ggml-cpu" ? "(-.+)?" : ""}\\.(so|dll)`
      )
      if (!names.some((file) => pattern.test(file))) {
        die(`no ${name} library in ${libraries}: ${names.join(", ")}`)
      }
    }
    for (const name of names) {
      copyFileSync(join(libraries, name), join(out, name))
    }
    if (windows) {
      for (const path of vcRuntime()) {
        copyFileSync(path, join(out, path.split(/[\\/]/).pop()))
      }
    }
  }

  const notice = join(SRC_TAURI, "apps", NAME, "NOTICE.md")
  if (existsSync(notice)) copyFileSync(notice, join(out, "NOTICE.md"))
}

/** Build for `target` and fill `out`. */
export function buildSpeech({ target, out, vulkan = true }) {
  console.log(`[build-speech] building ${NAME} with its engine for ${target}`)
  gather(build(target, vulkan), target, vulkan, out)
  console.log(`[build-speech] ${out}: ${readdirSync(out).join(", ")}`)
}

if (
  existsSync(process.argv[1] ?? "") &&
  realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  const args = parseArgs(process.argv.slice(2))
  if (args.cacheKey) {
    console.log(cacheKey())
  } else {
    buildSpeech({
      target: args.target ?? hostTriple(),
      out: args.out ?? join(TARGET_DIR, "dist"),
      vulkan: args.vulkan,
    })
  }
}
