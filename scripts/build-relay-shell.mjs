// Builds the relay Shell (`relay-shell/`) into the directory `codeg-relay`
// serves it from, and the mobile app's launcher (`relay-shell/src/native/`)
// into the mobile app's `frontendDist`.
//
// The product is committed (`src-tauri/apps/codeg-relay/shell/`) so building
// the relay never needs node: `include_dir!` embeds the directory at compile
// time, the relay's release binaries and Docker image build from a Rust
// toolchain alone, and a contributor working only on the Rust side still gets
// a relay that serves a working Shell. Run this whenever `relay-shell/`
// changes; CI checks that the committed files match their source.
//
// Layout (the relay serves it as is):
//   index.html          <- relay-shell/static/index.html
//   __relay/shell.js    <- relay-shell/src/main.ts (ES module, the page)
//   __relay/sw.js       <- relay-shell/src/sw.ts   (classic script, the SW)
//   __relay/shell.css   <- relay-shell/static/shell.css
//   __relay/icon.svg    <- relay-shell/static/icon.svg
//   __relay/*.png       <- relay-shell/static/*.png (home screen and
//                          manifest icons; the manifest itself is generated
//                          by the relay, which puts the computer's name in)
//
// The launcher (`src-tauri/apps/codeg-mobile/launcher/`, committed for the
// same reason: `tauri::generate_context!` embeds it when the app compiles):
//   index.html          <- relay-shell/static/native/index.html
//   launcher.js         <- relay-shell/src/native/main.ts (ES module)
//   shell.css           <- relay-shell/static/shell.css
//   launcher.css        <- relay-shell/static/native/launcher.css
//
// The worker carries the SHA-256 of every other file (`__RELAY_SHELL_DIGESTS__`,
// keyed by the path the browser asks for): it serves a cached Shell file only
// if it still hashes to that value, so a copy forged through the Cache API by
// a script on the same origin is never served (relay-shell/src/sw/
// shell-cache.ts). It also makes every Shell change a change of `sw.js`, which
// is what tells browsers to install the new Shell.
//
// esbuild transpiles without typechecking; `pnpm relay:shell:types` runs tsc
// over the same sources.

import { build } from "esbuild"
import { fileURLToPath } from "node:url"
import { dirname, join, relative, resolve, sep } from "node:path"
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import { createHash } from "node:crypto"
import { gzipSync } from "node:zlib"

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..")
const shellSrc = resolve(root, "relay-shell")
const shellOutDir = resolve(root, "src-tauri/apps/codeg-relay/shell")
const launcherOutDir = resolve(root, "src-tauri/apps/codeg-mobile/launcher")

// `--check` proves the committed files are the ones this source produces,
// rather than something hand-edited or forgotten. esbuild is deterministic for
// a given version and input, so a byte comparison is a fair test; a version
// bump that changes its output shows up here and is committed with the bump.
const check = process.argv.includes("--check")

// Syntax only: the oldest engines whose parsers the bundle must get through.
// The Shell's runtime requirements (WebCrypto X25519/Ed25519, module workers
// and so on) are newer still and are detected at runtime, not here.
const target = ["safari16", "chrome110", "firefox115"]
// The launcher goes further back: on an Android System WebView too old for
// the computers' pages (Chromium < 111) it must still run far enough to ask
// for the update (`relay-shell/src/native/webview.ts`). Android 11, the
// oldest the app installs on, shipped Chromium 83.
const launcherTarget = ["safari16", "chrome80"]

const banner =
  "/* GENERATED - do not edit. Built from relay-shell/ by " +
  "scripts/build-relay-shell.mjs (pnpm relay:shell). */"

async function bundle(entry, format, define = {}, syntax = target) {
  const result = await build({
    entryPoints: [resolve(shellSrc, entry)],
    write: false,
    bundle: true,
    format,
    platform: "browser",
    target: syntax,
    minify: true,
    legalComments: "none",
    banner: { js: banner },
    define,
    logLevel: "warning",
  })
  return result.outputFiles[0].contents
}

function copy(file) {
  return readFileSync(resolve(shellSrc, file))
}

const SW_FILE = "__relay/sw.js"

// Keys are paths relative to the target's directory, always with forward
// slashes.
const outputs = new Map([
  ["index.html", copy("static/index.html")],
  // The page loads it with `<script type="module">`.
  ["__relay/shell.js", await bundle("src/main.ts", "esm")],
  ["__relay/shell.css", copy("static/shell.css")],
  ["__relay/icon.svg", copy("static/icon.svg")],
  ...readdirSync(resolve(shellSrc, "static"))
    .filter((name) => name.endsWith(".png"))
    .sort()
    .map((name) => [`__relay/${name}`, copy(`static/${name}`)]),
])

// The path the browser asks for: the relay serves `index.html` at `/`.
function urlPath(name) {
  return name === "index.html" ? "/" : `/${name}`
}

// Sorted, so the worker's bytes depend only on the files' contents.
const digests = Object.fromEntries(
  [...outputs]
    .map(([name, bytes]) => [
      urlPath(name),
      createHash("sha256").update(bytes).digest("hex"),
    ])
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
)

// Registered as a classic service worker: module service workers are not
// supported by every browser the Shell targets, and a classic script needs no
// `type` option on `register()`. Built last: it embeds the others' hashes (a
// JSON string literal the worker parses).
outputs.set(
  SW_FILE,
  await bundle("src/sw.ts", "iife", {
    __RELAY_SHELL_DIGESTS__: JSON.stringify(JSON.stringify(digests)),
  })
)

// The launcher runs in the app's WebView: WKWebView on iOS 17 and up, the
// Android System WebView the app requires.
const launcherOutputs = new Map([
  ["index.html", copy("static/native/index.html")],
  [
    "launcher.js",
    await bundle("src/native/main.ts", "esm", {}, launcherTarget),
  ],
  ["shell.css", copy("static/shell.css")],
  ["launcher.css", copy("static/native/launcher.css")],
])

const targets = [
  { outDir: shellOutDir, outputs, what: "relay Shell bundle" },
  { outDir: launcherOutDir, outputs: launcherOutputs, what: "mobile launcher" },
]

function listFiles(outDir, dir = outDir) {
  if (!existsSync(dir)) return []
  const files = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) files.push(...listFiles(outDir, path))
    else files.push(relative(outDir, path).split(sep).join("/"))
  }
  return files
}

function readCommitted(outDir, name) {
  try {
    return readFileSync(resolve(outDir, name))
  } catch {
    return null
  }
}

let failed = false
for (const { outDir, outputs, what } of targets) {
  // The directory is embedded whole, so a file nothing produces any more
  // would still be served: it counts as stale too.
  const extra = listFiles(outDir).filter((name) => !outputs.has(name))

  if (check) {
    const stale = []
    for (const [name, built] of outputs) {
      const committed = readCommitted(outDir, name)
      if (committed === null) stale.push(`${name} (missing)`)
      else if (!Buffer.from(built).equals(committed)) stale.push(name)
    }
    for (const name of extra) stale.push(`${name} (not produced by the build)`)
    if (stale.length > 0) {
      console.error(
        `${relative(root, outDir)} does not match relay-shell/:\n` +
          stale.map((name) => `  ${name}`).join("\n") +
          "\nRun `pnpm relay:shell` and commit the result."
      )
      failed = true
    } else {
      console.log(`the ${what} is up to date with relay-shell/`)
    }
  } else {
    for (const [name, built] of outputs) {
      const path = resolve(outDir, name)
      // Unchanged files keep their mtime, so cargo does not rebuild for
      // nothing.
      const committed = readCommitted(outDir, name)
      if (committed === null || !Buffer.from(built).equals(committed)) {
        mkdirSync(dirname(path), { recursive: true })
        writeFileSync(path, built)
      }
      const kb = (n) => `${(n / 1024).toFixed(1)} KB`
      console.log(
        `${name.padEnd(32)} ${kb(built.length).padStart(9)}` +
          `  (gzip ${kb(gzipSync(built).length)})`
      )
    }
    for (const name of extra) {
      rmSync(resolve(outDir, name))
      console.log(`removed ${name}`)
    }
    console.log(`-> ${relative(root, outDir)}`)
  }
}
if (failed) process.exit(1)
