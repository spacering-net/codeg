#!/usr/bin/env node
// The local HTTP service of the end-to-end fixtures (Codeg's extensions plan
// §11.5 FX, §11.9): an extension index (`index.json`, format 1) whose
// sources point at the local fake GitHub, the local fake npm registry and
// this service's own archives, the archives themselves, and a negative
// index of packages Codeg must refuse.
//
//   node fixtures-http.mjs [--repo <examples repo>] [--cp <n>] [--port 47314]
//        [--host 127.0.0.1] [--github-name spacering-net/codeg-extension-examples]
//        [--sources jira=github,command-guard=npm,sentry=archive,theme-dusk=github]
//
// Routes:
// - `/index.json`: one entry per example of `fixtures/cp-<n>` (id, title,
//   description from its manifest), its version's source by `--sources`
//   (default github): `github` → `<github-name>/<dir>/dist#<commit sha>`
//   (pinned: the branch moves on an advance), `npm` →
//   `<dist/package.json name>@<version>`, `archive` → this service's zip with
//   its sha256. After `POST /_fx/advance` each entry also lists the version of
//   `fixtures/cp-<n>-next`, the same way.
// - `/archives/cp-<n>/<dir>.zip` (files at the root), `<dir>.tar.gz` (under a
//   top directory `<dir>/`), `<dir>-macos.zip` (with a top-level `__MACOSX/`,
//   D88); `/archives/cp-<n>-next/…` the same for the successor commit;
//   `/archives/sha256.txt` lists every archive's sha256.
// - `/index-negative.json`: an entry whose version is not the package's
//   (`codeg.theme-dusk` 9.9.9), an archive with a wrong sha256
//   (`codeg.command-guard`), a zip with a path leaving the package
//   (`fx.traversal`), a tar.gz with a link leaving it (`fx.symlink`); their
//   archives under `/archives/negative/`.
// - Control: `GET /_fx/state`, `POST /_fx/advance`, `POST /_fx/reset`.

import { parseArgs } from "node:util"
import {
  DEFAULT_EXAMPLES,
  DEFAULT_HOST,
  bytes,
  closeOnSignal,
  commitTime,
  entriesOf,
  examplesAt,
  fail,
  fixtureBranch,
  isMain,
  json,
  log,
  nextCommit,
  notFound,
  portArg,
  readTree,
  serve,
  sha256Hex,
  tgz,
  zip,
} from "./lib/common.mjs"
import { packageName } from "./fake-npm.mjs"

const SERVICE = "fixtures-http"
const KINDS = new Set(["github", "npm", "archive"])
export const DEFAULT_SOURCES =
  "jira=github,command-guard=npm,sentry=archive,theme-dusk=github"

/** `a=github,b=npm` → Map. */
export function parseSources(text) {
  const out = new Map()
  for (const part of String(text ?? "").split(",")) {
    if (!part.trim()) continue
    const [dir, kind] = part.split("=").map((s) => s.trim())
    if (!dir || !KINDS.has(kind))
      throw new Error(
        `--sources: "${part}" is not <example>=github|npm|archive`
      )
    out.set(dir, kind)
  }
  return out
}

/** A minimal manifest (as codeg-extension's `minimal_manifest_json`). */
const minimalManifest = (id) =>
  Buffer.from(
    `${JSON.stringify({ format: 1, id, version: "0.1.0", codeg: ">=0.0.0", api: 1, title: { en: id } }, null, 2)}\n`
  )

/** The service's index, archives and request handler; `start` serves it. */
export function createFixtures(options) {
  const repo = options.repo
  const { cp, branch, commit } = fixtureBranch(repo, options.cp)
  const sources = options.sources
  const archives = new Map() // path → bytes
  const state = { advanced: false }
  let origin = ""

  /** Builds the archives of commit `at` under `/archives/<label>/`; the examples. */
  function buildArchives(at, label) {
    const mtime = commitTime(repo, at)
    const examples = examplesAt(repo, at)
    for (const example of examples) {
      const files = readTree(repo, `${at}:${example.dir}/dist`).filter(
        (f) => !f.symlink
      )
      archives.set(
        `/archives/${label}/${example.dir}.zip`,
        zip(entriesOf(files))
      )
      archives.set(
        `/archives/${label}/${example.dir}.tar.gz`,
        tgz(entriesOf(files, `${example.dir}/`), mtime)
      )
      const macos = [
        ...entriesOf(files),
        {
          path: "__MACOSX/._codeg-extension.json",
          data: Buffer.from([0, 5, 22, 7, 0, 2, 0, 0]),
          executable: false,
        },
        {
          path: "__MACOSX/dist/._index.js",
          data: Buffer.from([0, 5, 22, 7, 0, 2, 0, 0]),
          executable: false,
        },
      ]
      archives.set(`/archives/${label}/${example.dir}-macos.zip`, zip(macos))
    }
    return examples
  }

  const base = buildArchives(commit, `cp-${cp}`)
  const next = nextCommit(repo, cp)
  const nextExamples = next ? buildArchives(next, `cp-${cp}-next`) : []

  // negative packages
  archives.set(
    "/archives/negative/traversal.zip",
    zip([
      {
        path: "codeg-extension.json",
        data: minimalManifest("fx.traversal"),
        executable: false,
      },
      {
        path: "../escape.txt",
        data: Buffer.from("outside the package\n"),
        executable: false,
      },
    ])
  )
  archives.set(
    "/archives/negative/symlink.tar.gz",
    tgz([
      {
        path: "fx-symlink/codeg-extension.json",
        data: minimalManifest("fx.symlink"),
        executable: false,
      },
      { path: "fx-symlink/passwd", symlink: "/etc/passwd" },
    ])
  )

  const archiveUrl = (path) => `${origin}${path}`

  function sourceOf(example, at, label) {
    const kind = sources.get(example.dir) ?? "github"
    if (kind === "npm") {
      const version =
        typeof example.pkg?.version === "string"
          ? example.pkg.version
          : example.manifest.version
      return { npm: `${packageName(example)}@${version}` }
    }
    if (kind === "archive") {
      const path = `/archives/${label}/${example.dir}.zip`
      return {
        archive: archiveUrl(path),
        sha256: sha256Hex(archives.get(path)),
      }
    }
    return { github: `${options.githubName}/${example.dir}/dist#${at}` }
  }

  function index() {
    const entries = new Map()
    const add = (example, at, label) => {
      const m = example.manifest
      const entry = entries.get(m.id) ?? {
        id: m.id,
        title: m.title ?? { en: m.id },
        ...(m.description ? { description: m.description } : {}),
        versions: [],
      }
      entry.versions.push({
        version: m.version,
        source: sourceOf(example, at, label),
      })
      entries.set(m.id, entry)
    }
    for (const example of base) add(example, commit, `cp-${cp}`)
    if (state.advanced)
      for (const example of nextExamples) add(example, next, `cp-${cp}-next`)
    return {
      format: 1,
      name: `Codeg FX fixtures (CP-${cp})`,
      extensions: [...entries.values()],
    }
  }

  function negativeIndex() {
    const byDir = new Map(base.map((e) => [e.dir, e]))
    const out = []
    const theme = byDir.get("theme-dusk")
    if (theme) {
      const path = `/archives/cp-${cp}/theme-dusk.zip`
      out.push({
        id: theme.manifest.id,
        title: { en: "Version mismatch (the package is not 9.9.9)" },
        versions: [
          {
            version: "9.9.9",
            source: {
              archive: archiveUrl(path),
              sha256: sha256Hex(archives.get(path)),
            },
          },
        ],
      })
    }
    const guard = byDir.get("command-guard")
    if (guard) {
      out.push({
        id: guard.manifest.id,
        title: { en: "Wrong sha256" },
        versions: [
          {
            version: guard.manifest.version,
            source: {
              archive: archiveUrl(`/archives/cp-${cp}/command-guard.zip`),
              sha256: "0".repeat(64),
            },
          },
        ],
      })
    }
    for (const [id, path, title] of [
      [
        "fx.traversal",
        "/archives/negative/traversal.zip",
        "A path leaving the package",
      ],
      [
        "fx.symlink",
        "/archives/negative/symlink.tar.gz",
        "A link leaving the package",
      ],
    ]) {
      out.push({
        id,
        title: { en: title },
        versions: [
          {
            version: "0.1.0",
            source: {
              archive: archiveUrl(path),
              sha256: sha256Hex(archives.get(path)),
            },
          },
        ],
      })
    }
    return {
      format: 1,
      name: `Codeg FX negative fixtures (CP-${cp})`,
      extensions: out,
    }
  }

  function handler(req, url) {
    if (url.pathname === "/_fx/state")
      return json(200, {
        cp,
        branch,
        commit,
        next,
        advanced: state.advanced,
        archives: [...archives.keys()],
      })
    if (url.pathname === "/_fx/advance" && req.method === "POST") {
      if (!next)
        return json(409, {
          message: `no fixtures/cp-${cp}-next branch: run the examples repository's scripts/fixture-refs.mjs --cp ${cp}`,
        })
      state.advanced = true
      return json(200, { advanced: true })
    }
    if (url.pathname === "/_fx/reset" && req.method === "POST") {
      state.advanced = false
      return json(200, { advanced: false })
    }
    if (req.method !== "GET" && req.method !== "HEAD")
      return json(405, { message: "Method Not Allowed" })
    if (url.pathname === "/index.json") return json(200, index())
    if (url.pathname === "/index-negative.json")
      return json(200, negativeIndex())
    if (url.pathname === "/archives/sha256.txt") {
      const lines = [...archives.entries()]
        .map(([path, data]) => `${sha256Hex(data)}  ${path}`)
        .join("\n")
      return bytes(Buffer.from(`${lines}\n`), "text/plain; charset=utf-8")
    }
    const data = archives.get(url.pathname)
    if (!data) return notFound()
    return bytes(
      data,
      url.pathname.endsWith(".zip") ? "application/zip" : "application/gzip"
    )
  }

  return {
    cp,
    branch,
    commit,
    base,
    handler,
    index,
    negativeIndex,
    setOrigin(value) {
      origin = value
    },
  }
}

/** Serves it; resolves to `{ fixtures, server, origin }`. */
export async function start(options) {
  const fixtures = createFixtures(options)
  const { server, origin } = await serve({
    service: SERVICE,
    host: options.host,
    port: options.port,
    handler: fixtures.handler,
  })
  fixtures.setOrigin(origin)
  return { fixtures, server, origin }
}

export function optionsFrom(argv) {
  const { values } = parseArgs({
    args: argv,
    options: {
      repo: {
        type: "string",
        default: process.env.EXAMPLES ?? DEFAULT_EXAMPLES,
      },
      cp: { type: "string" },
      port: { type: "string" },
      host: { type: "string", default: DEFAULT_HOST },
      "github-name": {
        type: "string",
        default: "spacering-net/codeg-extension-examples",
      },
      sources: { type: "string", default: DEFAULT_SOURCES },
    },
  })
  return {
    repo: values.repo,
    cp: values.cp,
    port: portArg(values.port, 47314),
    host: values.host,
    githubName: values["github-name"],
    sources: parseSources(values.sources),
  }
}

async function main() {
  let running
  try {
    running = await start(optionsFrom(process.argv.slice(2)))
  } catch (err) {
    fail(SERVICE, err.message)
  }
  const { fixtures, server, origin } = running
  log(
    SERVICE,
    `${origin}/index.json (${fixtures.branch} @ ${fixtures.commit}); negative: ${origin}/index-negative.json`
  )
  closeOnSignal(SERVICE, [server])
}

if (isMain(import.meta.url)) await main()
