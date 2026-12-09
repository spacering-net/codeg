#!/usr/bin/env node
// A fake GitHub for end-to-end runs (Codeg's extensions plan §11.5 FX,
// §11.9): the I3 test double (codeg-harness sources/github.rs tests) as a
// service of its own. Codeg reaches it through the debug-only overrides
// CODEG_EXT_GITHUB_API_BASE (the API port) and CODEG_EXT_GITHUB_CODELOAD_BASE
// (the codeload port).
//
//   node fake-github.mjs [--repo <examples repo>] [--cp <n>]
//        [--api-port 47311] [--codeload-port 47312] [--host 127.0.0.1]
//        [--name spacering-net/codeg-extension-examples]
//        [--private-name fx-private/codeg-extension-examples] [--limited-name fx-limited/codeg-extension-examples]
//        [--token fx-github-token] [--login fx-user] [--release-example theme-dusk]
//
// What it serves, all from the local examples repository (`git archive`
// reads committed files only):
// - three names for the same repository: the public one; a private one
//   (anonymous requests get 404, as GitHub answers them; `Authorization:
//   Bearer|token <token>` opens it); a rate-limited one (anonymous requests
//   get 403 with `x-ratelimit-remaining: 0`);
// - one branch, the checkpoint's test branch `fixtures/cp-<n>`, which is also
//   the default branch, and the tags whose commit is on it (lightweight and
//   annotated); commits on it, by SHA;
// - the latest release: its tag is `fixtures/cp-<n>/light` (or `cp/<n>/fixture`)
//   and its `codeg-extension.zip` asset is `<release-example>/dist`, zipped;
// - the API under `/` and under `/api/v3` (GitHub Enterprise, for an account
//   whose server URL is this port); `GET /user` answers a valid token;
// - codeload: `/<owner>/<repo>/tar.gz/<sha>` (top directory
//   `<owner>-<repo>-<sha7>/`), the release download; the API's
//   `/tarball/<sha>` and asset URLs redirect there (another origin: Codeg
//   drops the token on that hop), the private repository's with a signature.
//
// Control (API port): `GET /_fx/state`; `POST /_fx/advance` moves the branch
// to `fixtures/cp-<n>-next` (made by the examples repository's
// scripts/fixture-refs.mjs), so an installed branch has an update;
// `POST /_fx/reset` moves it back.

import { createHmac, randomBytes } from "node:crypto"
import { parseArgs } from "node:util"
import {
  DEFAULT_EXAMPLES,
  DEFAULT_HOST,
  bearerOf,
  bytes,
  closeOnSignal,
  commitOf,
  entriesOf,
  examplesAt,
  fail,
  fixtureBranch,
  git,
  isAncestor,
  isMain,
  json,
  log,
  nextCommit,
  notFound,
  portArg,
  readTree,
  redirect,
  serve,
  typeOf,
  zip,
} from "./lib/common.mjs"

const SERVICE = "fake-github"
export const RELEASE_ASSET_NAME = "codeg-extension.zip"
const SHA = /^[0-9a-f]{40}$/i

/** The fake's state and request handlers; `start` serves them. */
export function createGithub(options) {
  const repo = options.repo
  const { cp, branch, commit: fixtureCommit } = fixtureBranch(repo, options.cp)
  const names = new Map([
    [options.name.toLowerCase(), "public"],
    [options.privateName.toLowerCase(), "private"],
    [options.limitedName.toLowerCase(), "limited"],
  ])
  const token = options.token
  const signingKey = randomBytes(16)
  const state = { tip: fixtureCommit, advanced: false, tagCache: null }
  let codeloadOrigin = ""
  const zips = new Map()

  const sign = (path) =>
    createHmac("sha256", signingKey).update(path).digest("hex")

  /** Tags whose commit is on the served branch: name → { object, type, commit }. */
  function tags() {
    if (state.tagCache) return state.tagCache
    const out = new Map()
    const lines = git(repo, [
      "for-each-ref",
      "--format=%(refname:strip=2)%09%(objecttype)%09%(objectname)%09%(*objectname)",
      "refs/tags/",
    ])
    for (const line of lines.split("\n")) {
      if (!line) continue
      const [name, type, object, peeled] = line.split("\t")
      const commit = type === "tag" ? peeled : object
      if (!commit || typeOf(repo, commit) !== "commit") continue
      if (!isAncestor(repo, commit, state.tip)) continue
      out.set(name, { object, type, commit })
    }
    state.tagCache = out
    return out
  }

  /** The latest release: a tag on the branch and the example zipped as its asset. */
  function release() {
    const all = tags()
    const tag = [`fixtures/cp-${cp}/light`, `cp/${cp}/fixture`].find((t) =>
      all.has(t)
    )
    if (!tag || !options.releaseExample) return null
    const commit = all.get(tag).commit
    const key = `${commit}:${options.releaseExample}`
    if (!zips.has(key)) {
      let files
      try {
        files = readTree(
          repo,
          `${commit}:${options.releaseExample}/dist`
        ).filter((f) => !f.symlink)
      } catch {
        return null
      }
      zips.set(key, zip(entriesOf(files)))
    }
    return { tag, commit, asset: zips.get(key) }
  }

  const servedCommit = (sha) =>
    SHA.test(sha) &&
    typeOf(repo, sha) === "commit" &&
    isAncestor(repo, sha, state.tip)

  /** Who may see `kind` with the request's token: null, or the refusal. */
  function gate(kind, req) {
    const given = bearerOf(req)
    if (given !== null && given !== token)
      return json(401, { message: "Bad credentials" })
    if (kind === "private" && given !== token) return notFound()
    if (kind === "limited" && given !== token) {
      const reset = Math.floor(Date.now() / 1000) + 3600
      return json(
        403,
        {
          message:
            "API rate limit exceeded for 127.0.0.1. (But here's the good news: Authenticated requests get a higher rate limit.)",
        },
        {
          "x-ratelimit-limit": "60",
          "x-ratelimit-remaining": "0",
          "x-ratelimit-reset": String(reset),
          "x-ratelimit-resource": "core",
        }
      )
    }
    return null
  }

  function repoJson(full, kind, apiOrigin) {
    const [owner, name] = full.split("/")
    return {
      id: 1,
      name,
      full_name: full,
      private: kind === "private",
      owner: { login: owner, id: 1, type: "Organization" },
      html_url: `https://github.com/${full}`,
      url: `${apiOrigin}/repos/${full}`,
      default_branch: branch,
      archived: false,
      license: { spdx_id: "MIT" },
    }
  }

  /** The API: `GET /[api/v3/]repos/{owner}/{repo}…`, `/user`, and the control routes. */
  function api(req, url) {
    if (url.pathname === "/_fx/state")
      return json(200, {
        cp,
        branch,
        fixtureCommit,
        tip: state.tip,
        advanced: state.advanced,
        tags: [...tags().keys()],
      })
    if (url.pathname === "/_fx/advance" && req.method === "POST") {
      const next = nextCommit(repo, cp)
      if (!next)
        return json(409, {
          message: `no fixtures/cp-${cp}-next branch: run the examples repository's scripts/fixture-refs.mjs --cp ${cp}`,
        })
      Object.assign(state, { tip: next, advanced: true, tagCache: null })
      log(SERVICE, `${branch} → ${next}`)
      return json(200, { branch, tip: next })
    }
    if (url.pathname === "/_fx/reset" && req.method === "POST") {
      Object.assign(state, {
        tip: fixtureCommit,
        advanced: false,
        tagCache: null,
      })
      return json(200, { branch, tip: fixtureCommit })
    }
    if (req.method !== "GET" && req.method !== "HEAD")
      return json(405, { message: "Method Not Allowed" })

    const apiPrefix = url.pathname.startsWith("/api/v3/") ? "/api/v3" : ""
    const apiOrigin = `${url.protocol}//${req.headers.host ?? url.host}${apiPrefix}`
    const path = url.pathname.slice(apiPrefix.length)
    if (path === "/user") {
      return bearerOf(req) === token
        ? json(200, { login: options.login, id: 1, type: "User" })
        : json(401, { message: "Requires authentication" })
    }
    const match = /^\/repos\/([^/]+)\/([^/]+)(\/.*)?$/.exec(path)
    if (!match) return notFound()
    const full = `${decodeURIComponent(match[1])}/${decodeURIComponent(match[2])}`
    const kind = names.get(full.toLowerCase())
    if (!kind) return notFound()
    const refused = gate(kind, req)
    if (refused) return refused
    const rest = match[3] ?? ""

    if (rest === "" || rest === "/")
      return json(200, repoJson(full, kind, apiOrigin))

    if (rest.startsWith("/git/commits/")) {
      const sha = rest.slice("/git/commits/".length).toLowerCase()
      if (!servedCommit(sha)) return notFound()
      return json(200, {
        sha,
        tree: { sha: git(repo, ["rev-parse", `${sha}^{tree}`]) },
        message: git(repo, ["show", "-s", "--format=%s", sha]),
      })
    }

    const refMatch = /^\/git\/ref\/(heads|tags)\/(.+)$/.exec(rest)
    if (refMatch) {
      const name = refMatch[2].split("/").map(decodeURIComponent).join("/")
      if (refMatch[1] === "heads") {
        if (name !== branch) return notFound()
        return json(200, {
          ref: `refs/heads/${name}`,
          object: { type: "commit", sha: state.tip },
        })
      }
      const tag = tags().get(name)
      if (!tag) return notFound()
      return json(200, {
        ref: `refs/tags/${name}`,
        object: {
          type: tag.type === "tag" ? "tag" : "commit",
          sha: tag.object,
        },
      })
    }

    if (rest.startsWith("/git/tags/")) {
      const sha = rest.slice("/git/tags/".length).toLowerCase()
      const tag = [...tags().entries()].find(
        ([, t]) => t.type === "tag" && t.object === sha
      )
      if (!tag) return notFound()
      const text = git(repo, ["cat-file", "tag", sha])
      const object = /^object ([0-9a-f]{40})$/m.exec(text)?.[1]
      const type = /^type (\w+)$/m.exec(text)?.[1]
      return json(200, { sha, tag: tag[0], object: { type, sha: object } })
    }

    if (rest === "/releases/latest") {
      const latest = release()
      if (!latest) return notFound()
      return json(200, {
        id: 1,
        tag_name: latest.tag,
        draft: false,
        prerelease: false,
        assets: [
          {
            id: 1,
            name: RELEASE_ASSET_NAME,
            size: latest.asset.length,
            url: `${apiOrigin}/repos/${full}/releases/assets/1`,
            browser_download_url: `${codeloadOrigin}/${full}/releases/download/${encodeURIComponent(latest.tag)}/${RELEASE_ASSET_NAME}`,
          },
        ],
      })
    }

    if (rest === "/releases/assets/1") {
      const latest = release()
      if (!latest) return notFound()
      if (
        !String(req.headers.accept ?? "").includes("application/octet-stream")
      ) {
        return json(200, {
          id: 1,
          name: RELEASE_ASSET_NAME,
          size: latest.asset.length,
        })
      }
      const target = `/${full}/releases/download/${encodeURIComponent(latest.tag)}/${RELEASE_ASSET_NAME}`
      return redirect(`${codeloadOrigin}${target}?fx_sig=${sign(target)}`)
    }

    if (rest.startsWith("/tarball/")) {
      const sha = rest.slice("/tarball/".length).toLowerCase()
      if (!servedCommit(sha)) return notFound()
      const target = `/${full}/tar.gz/${sha}`
      return redirect(`${codeloadOrigin}${target}?fx_sig=${sign(target)}`)
    }

    return notFound()
  }

  /** codeload: source tarballs and release downloads. */
  function codeload(req, url) {
    if (req.method !== "GET" && req.method !== "HEAD")
      return json(405, { message: "Method Not Allowed" })
    const match =
      /^\/([^/]+)\/([^/]+)\/(tar\.gz\/([0-9a-fA-F]{40})|releases\/download\/(.+)\/([^/]+))$/.exec(
        url.pathname
      )
    if (!match) return notFound()
    const full = `${decodeURIComponent(match[1])}/${decodeURIComponent(match[2])}`
    const kind = names.get(full.toLowerCase())
    if (!kind) return notFound()
    // a private repository's downloads need the API's signed redirect
    if (
      kind === "private" &&
      url.searchParams.get("fx_sig") !== sign(url.pathname)
    )
      return notFound()
    if (match[4]) {
      const sha = match[4].toLowerCase()
      if (!servedCommit(sha)) return notFound()
      const [owner, name] = full.split("/")
      const body = git(
        repo,
        [
          "archive",
          "--format=tar.gz",
          `--prefix=${owner}-${name}-${sha.slice(0, 7)}/`,
          sha,
        ],
        { encoding: "buffer" }
      )
      return bytes(body, "application/x-gzip", {
        "content-disposition": `attachment; filename=${owner}-${name}-${sha.slice(0, 7)}.tar.gz`,
      })
    }
    const latest = release()
    if (
      !latest ||
      decodeURIComponent(match[5]) !== latest.tag ||
      match[6] !== RELEASE_ASSET_NAME
    )
      return notFound()
    return bytes(latest.asset, "application/zip")
  }

  return {
    cp,
    branch,
    fixtureCommit,
    state,
    api,
    codeload,
    setCodeloadOrigin(origin) {
      codeloadOrigin = origin
    },
  }
}

/** Starts both ports; resolves to `{ github, api, codeload }` (servers and origins). */
export async function start(options) {
  const github = createGithub(options)
  const codeload = await serve({
    service: `${SERVICE}/codeload`,
    host: options.host,
    port: options.codeloadPort,
    handler: github.codeload,
  })
  github.setCodeloadOrigin(codeload.origin)
  const api = await serve({
    service: `${SERVICE}/api`,
    host: options.host,
    port: options.apiPort,
    handler: github.api,
  })
  return { github, api, codeload }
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
      "api-port": { type: "string" },
      "codeload-port": { type: "string" },
      host: { type: "string", default: DEFAULT_HOST },
      name: {
        type: "string",
        default: "spacering-net/codeg-extension-examples",
      },
      "private-name": {
        type: "string",
        default: "fx-private/codeg-extension-examples",
      },
      "limited-name": {
        type: "string",
        default: "fx-limited/codeg-extension-examples",
      },
      token: { type: "string", default: "fx-github-token" },
      login: { type: "string", default: "fx-user" },
      "release-example": { type: "string", default: "theme-dusk" },
    },
  })
  return {
    repo: values.repo,
    cp: values.cp,
    apiPort: portArg(values["api-port"], 47311),
    codeloadPort: portArg(values["codeload-port"], 47312),
    host: values.host,
    name: values.name,
    privateName: values["private-name"],
    limitedName: values["limited-name"],
    token: values.token,
    login: values.login,
    releaseExample: values["release-example"] || null,
  }
}

async function main() {
  let options
  try {
    options = optionsFrom(process.argv.slice(2))
  } catch (err) {
    fail(SERVICE, err.message)
  }
  let running
  try {
    running = await start(options)
  } catch (err) {
    fail(SERVICE, err.message)
  }
  const { github, api, codeload } = running
  const examples = examplesAt(options.repo, github.fixtureCommit).map(
    (e) => e.dir
  )
  log(SERVICE, `API ${api.origin}, codeload ${codeload.origin}`)
  log(
    SERVICE,
    `${options.name} @ ${github.branch} (${github.fixtureCommit}); examples: ${examples.join(", ")}`
  )
  log(
    SERVICE,
    `also ${options.privateName} (token) and ${options.limitedName} (rate-limited)`
  )
  if (!commitOf(options.repo, `refs/heads/fixtures/cp-${github.cp}-next`)) {
    log(
      SERVICE,
      `no fixtures/cp-${github.cp}-next: /_fx/advance is unavailable`
    )
  }
  closeOnSignal(SERVICE, [api.server, codeload.server])
}

if (isMain(import.meta.url)) await main()
