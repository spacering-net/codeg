#!/usr/bin/env node
// A fake npm registry for end-to-end runs (Codeg's extensions plan §11.5 FX):
// the I2 test double (codeg-harness sources/npm.rs tests, `FakeRegistry`) as a
// service of its own. Codeg reaches it through the debug-only override
// CODEG_EXT_NPM_REGISTRY.
//
//   node fake-npm.mjs [--repo <examples repo>] [--cp <n>] [--port 47313]
//        [--host 127.0.0.1] [--token fx-npm-token]
//
// Routes, as the registry answers them: the packument at `/<name>` (a
// scope's `/` written `%2F`, or not), the tarball at
// `/<name>/-/<base>-<version>.tgz`; 404 for anything else.
//
// Packages, built at start from the checkpoint's test branch
// `fixtures/cp-<n>` of the local examples repository (each example's `dist/`,
// D87: its `dist/package.json` names the package and version), as npm packs
// them (everything under `package/`), with their sha512 integrity:
// - `@spacering-net/codeg-extension-<dir>`: public, dist-tags `latest` (and `next` after an
//   advance);
// - `@fx-private/codeg-extension-<dir>`: the same bytes; every request needs
//   `Authorization: Bearer <token>` (401 without);
// - `@fx-negative/bad-integrity`: listed with the integrity of other bytes;
// - `@fx-negative/no-sha512`: listed without `dist.integrity` (only the
//   sha1 `shasum`, as very old packages are).
//
// Control: `GET /_fx/state`; `POST /_fx/advance` publishes the versions of
// `fixtures/cp-<n>-next` (scripts/fixture-refs.mjs of the examples repository)
// and moves `latest` to them, keeping the old versions (`next` tags the new
// ones too); `POST /_fx/reset` takes them back.

import { parseArgs } from "node:util"
import {
  DEFAULT_EXAMPLES,
  DEFAULT_HOST,
  bearerOf,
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
  sha1Hex,
  sri512,
  tgz,
} from "./lib/common.mjs"

const SERVICE = "fake-npm"
export const PUBLIC_SCOPE = "@spacering-net"
export const PRIVATE_SCOPE = "@fx-private"
export const NEGATIVE_SCOPE = "@fx-negative"

/** The npm package name of an example: its `dist/package.json` name, else `@spacering-net/codeg-extension-<dir>`. */
export function packageName(example) {
  const name = example.pkg?.name
  return typeof name === "string" && name
    ? name
    : `${PUBLIC_SCOPE}/codeg-extension-${example.dir}`
}

/** `@spacering-net/codeg-extension-x` → `@fx-private/codeg-extension-x`. */
const privateName = (name) =>
  `${PRIVATE_SCOPE}/${name.includes("/") ? name.slice(name.indexOf("/") + 1) : name}`

/** The fake's packages and request handler; `start` serves it. */
export function createRegistry(options) {
  const repo = options.repo
  const { cp, branch, commit } = fixtureBranch(repo, options.cp)
  // package name → { versions: Map<version, { tarballPath, bytes, integrity }>, tags: { tag: version } }
  const packages = new Map()
  const tarballs = new Map()
  let origin = ""
  const state = { advanced: false, published: [] }

  const tarballPath = (name, version) =>
    `/${name}/-/${name.slice(name.lastIndexOf("/") + 1)}-${version}.tgz`

  function publish(
    name,
    version,
    data,
    { integrity = sri512(data), tags = ["latest"] } = {}
  ) {
    const pkg = packages.get(name) ?? { versions: new Map(), tags: {} }
    packages.set(name, pkg)
    const path = tarballPath(name, version)
    pkg.versions.set(version, { path, data, integrity, shasum: sha1Hex(data) })
    tarballs.set(path, data)
    for (const tag of tags) pkg.tags[tag] = version
    return { name, version, path }
  }

  /** The examples of `at` as npm tarballs: `[{ example, name, version, data }]`. */
  function packsAt(at) {
    const mtime = commitTime(repo, at)
    return examplesAt(repo, at).map((example) => {
      const files = readTree(repo, `${at}:${example.dir}/dist`).filter(
        (f) => !f.symlink
      )
      const version =
        typeof example.pkg?.version === "string"
          ? example.pkg.version
          : example.manifest.version
      return {
        example,
        name: packageName(example),
        version,
        data: tgz(entriesOf(files, "package/"), mtime),
      }
    })
  }

  function publishBase() {
    packages.clear()
    tarballs.clear()
    const packs = packsAt(commit)
    for (const p of packs) {
      publish(p.name, p.version, p.data)
      publish(privateName(p.name), p.version, p.data)
    }
    const sample = packs.find((p) => p.example.dir === "theme-dusk") ?? packs[0]
    if (sample) {
      // listed with the integrity of other bytes: the download must fail its check
      publish(`${NEGATIVE_SCOPE}/bad-integrity`, sample.version, sample.data, {
        integrity: sri512(Buffer.concat([sample.data, Buffer.from("x")])),
      })
      // listed without a sha512 integrity: refused before downloading
      publish(`${NEGATIVE_SCOPE}/no-sha512`, sample.version, sample.data, {
        integrity: null,
      })
    }
    return packs
  }

  function packument(name) {
    const pkg = packages.get(name)
    if (!pkg) return null
    const versions = {}
    for (const [version, v] of pkg.versions) {
      const dist = { tarball: `${origin}${v.path}`, shasum: v.shasum }
      if (v.integrity) dist.integrity = v.integrity
      versions[version] = { name, version, dist }
    }
    return { name, "dist-tags": { ...pkg.tags }, versions }
  }

  const isPrivate = (name) => name.startsWith(`${PRIVATE_SCOPE}/`)

  function handler(req, url) {
    if (url.pathname === "/_fx/state") {
      return json(200, {
        cp,
        branch,
        commit,
        advanced: state.advanced,
        packages: [...packages.keys()].map((name) => ({
          name,
          "dist-tags": packages.get(name).tags,
          versions: [...packages.get(name).versions.keys()],
        })),
      })
    }
    if (url.pathname === "/_fx/advance" && req.method === "POST") {
      if (state.advanced) return json(200, { published: state.published })
      const next = nextCommit(repo, cp)
      if (!next)
        return json(409, {
          message: `no fixtures/cp-${cp}-next branch: run the examples repository's scripts/fixture-refs.mjs --cp ${cp}`,
        })
      const published = []
      for (const p of packsAt(next)) {
        published.push(
          publish(p.name, p.version, p.data, { tags: ["latest", "next"] })
        )
        publish(privateName(p.name), p.version, p.data, {
          tags: ["latest", "next"],
        })
      }
      Object.assign(state, { advanced: true, published })
      log(
        SERVICE,
        `published ${published.map((p) => `${p.name}@${p.version}`).join(", ")}`
      )
      return json(200, { published })
    }
    if (url.pathname === "/_fx/reset" && req.method === "POST") {
      publishBase()
      Object.assign(state, { advanced: false, published: [] })
      return json(200, { reset: true })
    }
    if (req.method !== "GET" && req.method !== "HEAD")
      return json(405, { error: "method not allowed" })

    let path
    try {
      path = decodeURIComponent(url.pathname)
    } catch {
      return notFound()
    }
    const tarball = tarballs.get(path)
    const name = tarball ? path.slice(1, path.indexOf("/-/")) : path.slice(1)
    if (isPrivate(name) && bearerOf(req) !== options.token)
      return json(401, { error: "authentication required" })
    if (tarball) return bytes(tarball, "application/octet-stream")
    const doc = packument(name)
    return doc ? json(200, doc) : json(404, { error: "Not found" })
  }

  const packs = publishBase()
  return {
    cp,
    branch,
    commit,
    packs,
    packages,
    handler,
    setOrigin(value) {
      origin = value
    },
  }
}

/** Serves the registry; resolves to `{ registry, server, origin }`. */
export async function start(options) {
  const registry = createRegistry(options)
  const { server, origin } = await serve({
    service: SERVICE,
    host: options.host,
    port: options.port,
    handler: registry.handler,
  })
  registry.setOrigin(origin)
  return { registry, server, origin }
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
      token: { type: "string", default: "fx-npm-token" },
    },
  })
  return {
    repo: values.repo,
    cp: values.cp,
    port: portArg(values.port, 47313),
    host: values.host,
    token: values.token,
  }
}

async function main() {
  let running
  try {
    running = await start(optionsFrom(process.argv.slice(2)))
  } catch (err) {
    fail(SERVICE, err.message)
  }
  const { registry, server, origin } = running
  log(SERVICE, `${origin} (${registry.branch} @ ${registry.commit})`)
  for (const p of registry.packs)
    log(
      SERVICE,
      `${p.name}@${p.version} and ${privateName(p.name)}@${p.version} (token)`
    )
  closeOnSignal(SERVICE, [server])
}

if (isMain(import.meta.url)) await main()
