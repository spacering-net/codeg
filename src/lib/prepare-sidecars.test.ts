// @vitest-environment node

import { spawnSync } from "node:child_process"
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { fileURLToPath, pathToFileURL } from "node:url"
import { afterEach, describe, expect, it } from "vitest"

const script = fileURLToPath(
  new URL("../../src-tauri/scripts/prepare-sidecars.mjs", import.meta.url)
)
const bins = ["codeg-mcp", "codeg-computer-helper", "codeg-cli"]
const roots: string[] = []

afterEach(() => {
  for (const root of roots.splice(0))
    rmSync(root, { recursive: true, force: true })
})

// Exercise the complete Node staging CLI. The fake Cargo writes its build
// artifacts ONLY to its reported output, so a hardcoded lookup fails.
function prepare({
  shared = false,
  target = "x86_64-unknown-linux-gnu",
  metadata = "valid",
  // What speech.yml built, by file name, passed as `--speech-from`; `stale`
  // is a library an earlier staging left.
  engine,
  stale,
}: {
  shared?: boolean
  target?: string
  metadata?: string
  engine?: string[]
  stale?: string
} = {}) {
  const root = mkdtempSync(join(tmpdir(), "codeg-sidecar-output-"))
  roots.push(root)
  const crate = join(root, "src-tauri")
  const entry = join(crate, "scripts", "prepare-sidecars.mjs")
  mkdirSync(dirname(entry), { recursive: true })
  copyFileSync(script, entry)
  const output = shared
    ? join(root, "shared Cargo cache")
    : join(crate, "target")
  const preload = join(root, "cargo.mjs")
  const commands = join(root, "commands.jsonl")
  writeFileSync(
    preload,
    `import childProcess from "node:child_process"
import { syncBuiltinESMExports } from "node:module"
import { appendFileSync, mkdirSync, writeFileSync } from "node:fs"
import { join } from "node:path"
childProcess.execFileSync = (command, args) => {
  if (command !== "cargo") throw new Error("Unexpected command " + command)
  appendFileSync(process.env.CODEG_SIDECAR_TEST_COMMANDS, JSON.stringify(args) + "\\n")
  const output = process.env.CODEG_SIDECAR_TEST_OUTPUT
  if (args[0] === "build") {
    const target = args[args.indexOf("--target") + 1]
    const release = join(output, target, "release")
    mkdirSync(release, { recursive: true })
    for (const bin of ${JSON.stringify(bins)}) {
      writeFileSync(join(release, bin + (target.includes("windows") ? ".exe" : "")), "built:" + bin)
    }
    return null
  }
  if (args[0] === "metadata") {
    const mode = process.env.CODEG_SIDECAR_TEST_METADATA
    return JSON.stringify(mode === "missing" ? {} : {
      target_directory: mode === "relative" ? "relative-output" : output
    })
  }
  throw new Error("Unexpected Cargo operation " + args[0])
}
syncBuiltinESMExports()
`
  )
  const args = ["--target", target]
  if (engine) {
    const artifact = join(root, "artifact")
    mkdirSync(artifact)
    // As a workflow artifact arrives: without the executable bit.
    for (const file of engine)
      writeFileSync(join(artifact, file), `engine:${file}`, { mode: 0o644 })
    args.push("--speech-from", artifact)
  }
  if (stale) {
    mkdirSync(join(crate, "binaries", "codeg-speech"), { recursive: true })
    writeFileSync(join(crate, "binaries", "codeg-speech", stale), "old")
  }
  const result = spawnSync(
    process.execPath,
    ["--import", pathToFileURL(preload).href, entry, ...args],
    {
      cwd: root,
      env: {
        ...process.env,
        CODEG_SKIP_SIDECAR: "0",
        CODEG_SIDECAR_TEST_COMMANDS: commands,
        CODEG_SIDECAR_TEST_OUTPUT: output,
        CODEG_SIDECAR_TEST_METADATA: metadata,
      },
      encoding: "utf8",
    }
  )
  return { result, crate, commands, target, output }
}

describe("sidecar Cargo output staging", () => {
  it.each([false, true])(
    "copies every binary from the Cargo-reported output (shared=%s)",
    (shared) => {
      const { result, crate, target } = prepare({ shared })
      expect(result.status, result.stdout + result.stderr).toBe(0)
      for (const bin of bins) {
        const staged = join(crate, "binaries", `${bin}-${target}`)
        expect(readFileSync(staged, "utf8")).toBe(`built:${bin}`)
        if (process.platform !== "win32") {
          expect(statSync(staged).mode & 0o111).toBe(0o111)
        }
      }
    }
  )

  it("builds every sidecar package in one Cargo invocation", () => {
    const { result, commands, target } = prepare()
    expect(result.status, result.stdout + result.stderr).toBe(0)
    const builds = readFileSync(commands, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as string[])
      .filter((args) => args[0] === "build")
    expect(builds).toEqual([
      [
        "build",
        "--release",
        "-p",
        "codeg-mcp",
        "-p",
        "codeg-computer-helper",
        "-p",
        "codeg-cli",
        "--target",
        target,
      ],
    ])
  })

  it("preserves the Windows executable suffix with a configured output directory", () => {
    const target = "x86_64-pc-windows-msvc"
    const { result, crate } = prepare({ shared: true, target })
    expect(result.status, result.stdout + result.stderr).toBe(0)
    for (const bin of bins) {
      expect(
        readFileSync(join(crate, "binaries", `${bin}-${target}.exe`), "utf8")
      ).toBe(`built:${bin}`)
    }
  })

  it.each(["missing", "relative"])(
    "fails before staging when Cargo reports %s output metadata",
    (metadata) => {
      const { result, crate } = prepare({ shared: true, metadata })
      expect(result.status).toBe(1)
      expect(result.stderr).toContain("cannot determine Cargo output directory")
      expect(existsSync(join(crate, "binaries"))).toBe(false)
    }
  )
})

describe("speech engine staging", () => {
  it("stages none unless asked, and leaves what is there", () => {
    const { result, crate, commands } = prepare({ stale: "libold.so" })
    expect(result.status, result.stdout + result.stderr).toBe(0)
    expect(readdirSync(join(crate, "binaries", "codeg-speech"))).toEqual([
      "libold.so",
    ])
    expect(readFileSync(commands, "utf8")).not.toContain("codeg-speech")
  })

  // macOS does the same, but a macOS target also signs the helper's app.
  it("stages one file as a sidecar for Windows on ARM", () => {
    const target = "aarch64-pc-windows-msvc"
    const engine = ["codeg-speech.exe"]
    const { result, crate } = prepare({ target, engine })
    expect(result.status, result.stdout + result.stderr).toBe(0)
    const staged = join(crate, "binaries", `codeg-speech-${target}.exe`)
    expect(readFileSync(staged, "utf8")).toBe("engine:codeg-speech.exe")
    expect(existsSync(join(crate, "binaries", "codeg-speech"))).toBe(false)
  })

  it.each([
    ["x86_64-unknown-linux-gnu", ["codeg-speech", "libggml.so.0"]],
    ["aarch64-unknown-linux-gnu", ["codeg-speech", "libggml.so.0"]],
    ["x86_64-pc-windows-msvc", ["codeg-speech.exe", "ggml.dll"]],
  ])("stages a directory with its libraries for %s", (target, engine) => {
    const { result, crate } = prepare({ target, engine, stale: "libold.so" })
    expect(result.status, result.stdout + result.stderr).toBe(0)
    const dir = join(crate, "binaries", "codeg-speech")
    // Whole: a library of an older build would be loaded with the others.
    expect(readdirSync(dir).sort()).toEqual([...engine].sort())
    if (process.platform !== "win32" && target.includes("linux")) {
      expect(statSync(join(dir, "codeg-speech")).mode & 0o111).toBe(0o111)
    }
  })

  it("fails on an artifact without the program", () => {
    const { result } = prepare({ engine: ["libggml.so.0"] })
    expect(result.status).toBe(1)
    expect(result.stderr).toContain("no codeg-speech in")
  })
})

describe("speech engine build", () => {
  const script = new URL(
    "../../src-tauri/scripts/build-speech.mjs",
    import.meta.url
  ).href

  it("ships each library once, under the name it is loaded by", async () => {
    const { shippedLibraries } = await import(/* @vite-ignore */ script)
    expect(
      shippedLibraries([
        "libggml-base.so",
        "libggml-base.so.0",
        "libggml-base.so.0.9.8",
        "libggml-cpu-haswell.so",
        "libggml-vulkan.so",
        "libggml.so",
        "libggml.so.0",
        "libggml.so.0.9.8",
        "libtranscribe.so",
        "libtranscribe.so.0.6",
        "libtranscribe.so.0.6.0",
      ])
    ).toEqual([
      "libggml-base.so.0",
      "libggml-cpu-haswell.so",
      "libggml-vulkan.so",
      "libggml.so.0",
      "libtranscribe.so.0.6",
    ])
    expect(
      shippedLibraries(["ggml-cpu-x64.dll", "ggml.dll", "transcribe.dll"])
    ).toEqual(["ggml-cpu-x64.dll", "ggml.dll", "transcribe.dll"])
  })

  it("builds again for a new dependency, not for a new version of codeg", async () => {
    const { lockedPackages } = await import(/* @vite-ignore */ script)
    const lock = (own: string, serde: string, other: string) => `version = 4

[[package]]
name = "codeg-speech"
version = "${own}"
dependencies = [
 "codeg-protocol",
 "syn 2.0.1",
]

[[package]]
name = "codeg-protocol"
version = "${own}"
dependencies = [
 "serde",
]

[[package]]
name = "serde"
version = "${serde}"
source = "registry"
checksum = "abc"

[[package]]
name = "syn"
version = "1.0.0"
source = "registry"
checksum = "one"

[[package]]
name = "syn"
version = "2.0.1"
source = "registry"
checksum = "two"

[[package]]
name = "unrelated"
version = "${other}"
source = "registry"
checksum = "def"
`
    const packages = lockedPackages(
      lock("0.1.0", "1.0.0", "1.0.0"),
      "codeg-speech"
    )
    expect(packages).toEqual([
      "codeg-protocol",
      "codeg-speech",
      "serde 1.0.0 registry abc",
      "syn 2.0.1 registry two",
    ])
    expect(
      lockedPackages(lock("0.2.0", "1.0.0", "2.0.0"), "codeg-speech")
    ).toEqual(packages)
    expect(
      lockedPackages(lock("0.1.0", "1.0.1", "1.0.0"), "codeg-speech")
    ).not.toEqual(packages)
  })
})
