// Tests of the end-to-end fixture services (node --test scripts/ext-fixtures/test/fixtures.test.mjs): each fake runs on a
// free port over a throwaway examples repository and is asked what Codeg asks.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { createHash } from "node:crypto"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { after, before, describe, it } from "node:test"
import { gunzipSync } from "node:zlib"

import { start as startGithub } from "../fake-github.mjs"
import { start as startNpm } from "../fake-npm.mjs"
import { parseSources, start as startFixtures } from "../fixtures-http.mjs"
import { sri512 } from "../lib/common.mjs"

const TOKEN = "test-token"
const NPM_TOKEN = "npm-token"

/**
 * An examples repository: `main` with sources only, `fixtures/cp-3` with three built examples, its
 * successor `fixtures/cp-3-next` (versions one patch higher), and the tags fixture-refs.mjs makes.
 */
function examplesRepo() {
  const root = mkdtempSync(join(tmpdir(), "ext-fixtures-"))
  const repo = join(root, "examples")
  mkdirSync(repo)
  const git = (...args) =>
    execFileSync("git", ["-C", repo, ...args], {
      stdio: ["ignore", "pipe", "pipe"],
    })
      .toString("utf8")
      .trim()
  const write = (path, text) => {
    mkdirSync(dirname(join(repo, path)), { recursive: true })
    writeFileSync(join(repo, path), text)
  }
  git("init", "-q", "-b", "main")
  git("config", "user.name", "test")
  git("config", "user.email", "test@example.invalid")
  git("config", "commit.gpgsign", "false")
  git("config", "tag.gpgsign", "false")
  write("README.md", "# examples\n")
  git("add", ".")
  git("commit", "-q", "-m", "main")
  git("switch", "-q", "-c", "fixtures/cp-3")
  const examples = (version) => {
    for (const dir of ["board", "command-guard", "theme-dusk"]) {
      const manifest = {
        format: 1,
        id: `acme.${dir}`,
        version,
        codeg: ">=0.0.0",
        api: 1,
        title: { en: dir },
        description: { en: `The ${dir}` },
      }
      write(
        `${dir}/dist/codeg-extension.json`,
        `${JSON.stringify(manifest, null, 2)}\n`
      )
      write(
        `${dir}/dist/package.json`,
        `${JSON.stringify({ name: `@acme/extension-${dir}`, version }, null, 2)}\n`
      )
      write(`${dir}/dist/README.md`, `# ${dir}\n`)
    }
    write("board/dist/dist/index.js", "module.exports = {}\n")
  }
  examples("0.1.0")
  git("add", ".")
  git("commit", "-q", "-m", "fixtures")
  const fixture = git("rev-parse", "HEAD")
  git("tag", "fixtures/cp-3/light", fixture)
  git("tag", "-a", "-m", "annotated", "fixtures/cp-3/annotated", fixture)
  git("switch", "-q", "-c", "fixtures/cp-3-next")
  examples("0.1.1")
  git("add", ".")
  git("commit", "-q", "-m", "next")
  const next = git("rev-parse", "HEAD")
  git("tag", "fixtures/cp-3/next", next)
  git("switch", "-q", "main")
  // a commit on main only: not on the served branch
  write("NOTES.md", "main only\n")
  git("add", "NOTES.md")
  git("commit", "-q", "-m", "main only")
  const main = git("rev-parse", "HEAD")
  return { root, repo, main, fixture, next }
}

/** The paths of a (gzipped) tar's entries, and their types. */
function tarEntries(data) {
  const tar = data[0] === 0x1f && data[1] === 0x8b ? gunzipSync(data) : data
  const out = []
  for (let at = 0; at + 512 <= tar.length; ) {
    const header = tar.subarray(at, at + 512)
    if (header.every((b) => b === 0)) break
    const text = (from, len) =>
      header
        .subarray(from, from + len)
        .toString("utf8")
        .replace(/\0.*$/s, "")
    const name = text(0, 100)
    const prefix = text(345, 155)
    const size = parseInt(text(124, 12).trim() || "0", 8)
    out.push({
      path: prefix ? `${prefix}/${name}` : name,
      type: text(156, 1) || "0",
    })
    at += 512 + Math.ceil(size / 512) * 512
  }
  return out
}

const zipNames = (data) => {
  const names = []
  for (
    let at = 0;
    at + 30 <= data.length && data.readUInt32LE(at) === 0x04034b50;
  ) {
    const size = data.readUInt32LE(at + 18)
    const nameLength = data.readUInt16LE(at + 26)
    names.push(data.subarray(at + 30, at + 30 + nameLength).toString("utf8"))
    at += 30 + nameLength + data.readUInt16LE(at + 28) + size
  }
  return names
}

const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex")
const get = (url, headers = {}) => fetch(url, { headers, redirect: "manual" })
const getJson = async (url, headers) => {
  const res = await get(url, headers)
  return {
    status: res.status,
    body: res.status === 200 ? await res.json() : null,
    headers: res.headers,
  }
}
const post = (url) => fetch(url, { method: "POST" })
const body = async (res) => Buffer.from(await res.arrayBuffer())

let fx
let github
let npm
let fixtures

before(async () => {
  fx = examplesRepo()
  github = await startGithub({
    repo: fx.repo,
    cp: "3",
    apiPort: 0,
    codeloadPort: 0,
    host: "127.0.0.1",
    name: "spacering-net/codeg-extension-examples",
    privateName: "fx-private/codeg-extension-examples",
    limitedName: "fx-limited/codeg-extension-examples",
    token: TOKEN,
    login: "fx-user",
    releaseExample: "theme-dusk",
  })
  npm = await startNpm({
    repo: fx.repo,
    cp: "3",
    port: 0,
    host: "127.0.0.1",
    token: NPM_TOKEN,
  })
  fixtures = await startFixtures({
    repo: fx.repo,
    cp: "3",
    port: 0,
    host: "127.0.0.1",
    githubName: "spacering-net/codeg-extension-examples",
    sources: parseSources("board=archive,command-guard=npm"),
  })
})

after(() => {
  for (const s of [
    github?.api.server,
    github?.codeload.server,
    npm?.server,
    fixtures?.server,
  ])
    s?.close()
  if (fx) rmSync(fx.root, { recursive: true, force: true })
})

describe("fake github", () => {
  const repoUrl = () =>
    `${github.api.origin}/repos/spacering-net/codeg-extension-examples`

  it("fake github serves the fixture branch, its tags and the repository as GitHub does", async () => {
    const repo = await getJson(repoUrl())
    assert.equal(repo.status, 200)
    assert.equal(repo.body.default_branch, "fixtures/cp-3")
    assert.equal(repo.body.full_name, "spacering-net/codeg-extension-examples")

    const head = await getJson(`${repoUrl()}/git/ref/heads/fixtures/cp-3`)
    assert.deepEqual(head.body.object, { type: "commit", sha: fx.fixture })
    const light = await getJson(`${repoUrl()}/git/ref/tags/fixtures/cp-3/light`)
    assert.deepEqual(light.body.object, { type: "commit", sha: fx.fixture })
    // a ref name that only starts like one is not one
    assert.equal((await get(`${repoUrl()}/git/ref/heads/fixtures`)).status, 404)

    const tarball = await get(
      `${github.codeload.origin}/spacering-net/codeg-extension-examples/tar.gz/${fx.fixture}`
    )
    assert.equal(tarball.status, 200)
    const paths = tarEntries(await body(tarball)).map((e) => e.path)
    assert.ok(
      paths.includes(
        `spacering-net-codeg-extension-examples-${fx.fixture.slice(0, 7)}/theme-dusk/dist/codeg-extension.json`
      ),
      paths.join("\n")
    )
  })

  it("fake github follows an annotated tag and refuses commits off the served branches", async () => {
    const ref = await getJson(
      `${repoUrl()}/git/ref/tags/fixtures/cp-3/annotated`
    )
    assert.equal(ref.body.object.type, "tag")
    assert.notEqual(ref.body.object.sha, fx.fixture)
    const tag = await getJson(`${repoUrl()}/git/tags/${ref.body.object.sha}`)
    assert.deepEqual(tag.body.object, { type: "commit", sha: fx.fixture })

    assert.equal(
      (await get(`${repoUrl()}/git/commits/${fx.fixture}`)).status,
      200
    )
    // main is not served, nor is the next commit before an advance
    assert.equal((await get(`${repoUrl()}/git/commits/${fx.main}`)).status, 404)
    assert.equal((await get(`${repoUrl()}/git/commits/${fx.next}`)).status, 404)
    assert.equal((await get(`${repoUrl()}/git/ref/heads/main`)).status, 404)
    assert.equal(
      (await get(`${repoUrl()}/git/ref/tags/fixtures/cp-3/next`)).status,
      404
    )
    assert.equal(
      (
        await get(
          `${github.codeload.origin}/spacering-net/codeg-extension-examples/tar.gz/${fx.main}`
        )
      ).status,
      404
    )
  })

  it("fake github hides a private repository from anonymous requests and limits the limited one", async () => {
    const privateUrl = `${github.api.origin}/repos/fx-private/codeg-extension-examples`
    assert.equal((await get(privateUrl)).status, 404)
    assert.equal(
      (await get(privateUrl, { authorization: "Bearer wrong" })).status,
      401
    )
    const opened = await getJson(privateUrl, {
      authorization: `Bearer ${TOKEN}`,
    })
    assert.equal(opened.status, 200)
    assert.equal(opened.body.private, true)

    const limited = await get(
      `${github.api.origin}/repos/fx-limited/codeg-extension-examples`
    )
    assert.equal(limited.status, 403)
    assert.equal(limited.headers.get("x-ratelimit-remaining"), "0")
    assert.ok(
      Number(limited.headers.get("x-ratelimit-reset")) > Date.now() / 1000
    )
    assert.equal(
      (
        await get(
          `${github.api.origin}/repos/fx-limited/codeg-extension-examples`,
          {
            authorization: `token ${TOKEN}`,
          }
        )
      ).status,
      200
    )

    assert.equal(
      (
        await getJson(`${github.api.origin}/user`, {
          authorization: `Bearer ${TOKEN}`,
        })
      ).body.login,
      "fx-user"
    )
    assert.equal((await get(`${github.api.origin}/user`)).status, 401)
  })

  it("fake github redirects the Enterprise tarball and the release asset to codeload", async () => {
    const enterprise = `${github.api.origin}/api/v3/repos/fx-private/codeg-extension-examples`
    const redirected = await get(`${enterprise}/tarball/${fx.fixture}`, {
      authorization: `Bearer ${TOKEN}`,
    })
    assert.equal(redirected.status, 302)
    const location = redirected.headers.get("location")
    assert.ok(
      location.startsWith(
        `${github.codeload.origin}/fx-private/codeg-extension-examples/tar.gz/${fx.fixture}?fx_sig=`
      ),
      location
    )
    // codeload takes no token: the signed address is enough, the bare one is not
    assert.equal((await get(location)).status, 200)
    assert.equal(
      (await get(location.slice(0, location.indexOf("?")))).status,
      404
    )

    const latest = await getJson(`${repoUrl()}/releases/latest`)
    assert.equal(latest.body.tag_name, "fixtures/cp-3/light")
    const [asset] = latest.body.assets
    assert.equal(asset.name, "codeg-extension.zip")
    const described = await getJson(asset.url)
    assert.equal(described.body.name, "codeg-extension.zip")
    const toFile = await get(asset.url, { accept: "application/octet-stream" })
    assert.equal(toFile.status, 302)
    const file = await get(toFile.headers.get("location"))
    assert.equal(file.status, 200)
    const zipped = await body(file)
    assert.equal(zipped.length, asset.size)
    assert.deepEqual(zipNames(zipped).sort(), [
      "README.md",
      "codeg-extension.json",
      "package.json",
    ])
  })

  it("fake github moves the branch to the next commit on advance", async () => {
    assert.equal((await post(`${github.api.origin}/_fx/advance`)).status, 200)
    const head = await getJson(`${repoUrl()}/git/ref/heads/fixtures/cp-3`)
    assert.equal(head.body.object.sha, fx.next)
    assert.equal(
      (await get(`${repoUrl()}/git/ref/tags/fixtures/cp-3/next`)).status,
      200
    )
    assert.equal((await get(`${repoUrl()}/git/commits/${fx.next}`)).status, 200)
    assert.equal((await post(`${github.api.origin}/_fx/reset`)).status, 200)
    assert.equal(
      (await getJson(`${repoUrl()}/git/ref/heads/fixtures/cp-3`)).body.object
        .sha,
      fx.fixture
    )
  })
})

describe("fake npm", () => {
  it("fake npm serves packuments and tarballs whose integrity matches", async () => {
    const doc = await getJson(`${npm.origin}/@acme%2Fextension-board`)
    assert.equal(doc.status, 200)
    assert.deepEqual(doc.body["dist-tags"], { latest: "0.1.0" })
    const dist = doc.body.versions["0.1.0"].dist
    assert.equal(
      dist.tarball,
      `${npm.origin}/@acme/extension-board/-/extension-board-0.1.0.tgz`
    )
    const tarball = await body(await get(dist.tarball))
    assert.equal(sri512(tarball), dist.integrity)
    const paths = tarEntries(tarball)
      .map((e) => e.path)
      .sort()
    assert.deepEqual(paths, [
      "package/README.md",
      "package/codeg-extension.json",
      "package/dist/index.js",
      "package/package.json",
    ])
    // the same bytes every time (a restart does not change the integrity)
    assert.deepEqual(await body(await get(dist.tarball)), tarball)
    // the unescaped name is the same packument
    assert.equal(
      (await getJson(`${npm.origin}/@acme/extension-board`)).body.name,
      "@acme/extension-board"
    )
    assert.equal((await get(`${npm.origin}/@acme%2Fnothing`)).status, 404)
  })

  it("fake npm requires the token for the private scope only", async () => {
    const url = `${npm.origin}/@fx-private%2Fextension-board`
    assert.equal((await get(url)).status, 401)
    const doc = await getJson(url, { authorization: `Bearer ${NPM_TOKEN}` })
    assert.equal(doc.status, 200)
    const tarball = doc.body.versions["0.1.0"].dist.tarball
    assert.equal((await get(tarball)).status, 401)
    assert.equal(
      (await get(tarball, { authorization: `Bearer ${NPM_TOKEN}` })).status,
      200
    )
    // a public package does not mind a token
    assert.equal(
      (
        await get(`${npm.origin}/@acme%2Fextension-board`, {
          authorization: `Bearer ${NPM_TOKEN}`,
        })
      ).status,
      200
    )
  })

  it("fake npm lists the bad-integrity package with a wrong integrity", async () => {
    const bad = (await getJson(`${npm.origin}/@fx-negative%2Fbad-integrity`))
      .body
    const version = bad["dist-tags"].latest
    const tarball = await body(await get(bad.versions[version].dist.tarball))
    assert.notEqual(sri512(tarball), bad.versions[version].dist.integrity)
    const old = (await getJson(`${npm.origin}/@fx-negative%2Fno-sha512`)).body
    assert.equal(old.versions[version].dist.integrity, undefined)
    assert.ok(old.versions[version].dist.shasum)

    // an advance publishes the next versions under latest, keeping the old
    assert.equal((await post(`${npm.origin}/_fx/advance`)).status, 200)
    const advanced = (await getJson(`${npm.origin}/@acme%2Fextension-board`))
      .body
    assert.deepEqual(advanced["dist-tags"], { latest: "0.1.1", next: "0.1.1" })
    assert.deepEqual(Object.keys(advanced.versions).sort(), ["0.1.0", "0.1.1"])
    assert.equal((await post(`${npm.origin}/_fx/reset`)).status, 200)
    assert.deepEqual(
      (await getJson(`${npm.origin}/@acme%2Fextension-board`)).body[
        "dist-tags"
      ],
      { latest: "0.1.0" }
    )
  })
})

describe("fixtures http", () => {
  it("fixtures http serves an index whose sources point at the local services", async () => {
    const index = (await getJson(`${fixtures.origin}/index.json`)).body
    assert.equal(index.format, 1)
    const byId = Object.fromEntries(index.extensions.map((e) => [e.id, e]))
    assert.deepEqual(Object.keys(byId).sort(), [
      "acme.board",
      "acme.command-guard",
      "acme.theme-dusk",
    ])
    assert.deepEqual(byId["acme.theme-dusk"].versions, [
      {
        version: "0.1.0",
        source: {
          github: `spacering-net/codeg-extension-examples/theme-dusk/dist#${fx.fixture}`,
        },
      },
    ])
    assert.deepEqual(byId["acme.command-guard"].versions, [
      {
        version: "0.1.0",
        source: { npm: "@acme/extension-command-guard@0.1.0" },
      },
    ])
    const [board] = byId["acme.board"].versions
    assert.equal(
      board.source.archive,
      `${fixtures.origin}/archives/cp-3/board.zip`
    )
    assert.deepEqual(byId["acme.board"].title, { en: "board" })

    assert.equal((await post(`${fixtures.origin}/_fx/advance`)).status, 200)
    const advanced = (await getJson(`${fixtures.origin}/index.json`)).body
    const theme = advanced.extensions.find((e) => e.id === "acme.theme-dusk")
    assert.deepEqual(
      theme.versions.map((v) => v.version),
      ["0.1.0", "0.1.1"]
    )
    assert.equal(
      theme.versions[1].source.github,
      `spacering-net/codeg-extension-examples/theme-dusk/dist#${fx.next}`
    )
    assert.equal((await post(`${fixtures.origin}/_fx/reset`)).status, 200)
  })

  it("fixtures http serves archives whose sha256 the index states", async () => {
    const index = (await getJson(`${fixtures.origin}/index.json`)).body
    const [board] = index.extensions.find((e) => e.id === "acme.board").versions
    const zipped = await body(await get(board.source.archive))
    assert.equal(sha256(zipped), board.source.sha256)
    assert.deepEqual(zipNames(zipped).sort(), [
      "README.md",
      "codeg-extension.json",
      "dist/index.js",
      "package.json",
    ])

    const tgz = await body(
      await get(`${fixtures.origin}/archives/cp-3/board.tar.gz`)
    )
    assert.ok(tarEntries(tgz).every((e) => e.path.startsWith("board/")))
    const macos = zipNames(
      await body(await get(`${fixtures.origin}/archives/cp-3/board-macos.zip`))
    )
    assert.ok(macos.some((n) => n.startsWith("__MACOSX/")))
    assert.ok(macos.includes("codeg-extension.json"))

    const listed = (
      await (await get(`${fixtures.origin}/archives/sha256.txt`)).text()
    )
      .trim()
      .split("\n")
    assert.ok(
      listed.includes(`${board.source.sha256}  /archives/cp-3/board.zip`)
    )
    assert.equal(
      (await get(`${fixtures.origin}/archives/cp-3/nothing.zip`)).status,
      404
    )
  })

  it("fixtures http serves the negative index and its broken archives", async () => {
    const index = (await getJson(`${fixtures.origin}/index-negative.json`)).body
    const byId = Object.fromEntries(index.extensions.map((e) => [e.id, e]))
    assert.deepEqual(Object.keys(byId).sort(), [
      "acme.command-guard",
      "acme.theme-dusk",
      "fx.symlink",
      "fx.traversal",
    ])

    // the entry's version is not the package's
    const [mismatch] = byId["acme.theme-dusk"].versions
    assert.equal(mismatch.version, "9.9.9")
    assert.equal(
      sha256(await body(await get(mismatch.source.archive))),
      mismatch.source.sha256
    )
    // the sha256 is not the archive's
    const [wrong] = byId["acme.command-guard"].versions
    assert.notEqual(
      sha256(await body(await get(wrong.source.archive))),
      wrong.source.sha256
    )

    const traversal = await body(
      await get(byId["fx.traversal"].versions[0].source.archive)
    )
    assert.ok(zipNames(traversal).includes("../escape.txt"))
    const symlink = tarEntries(
      await body(await get(byId["fx.symlink"].versions[0].source.archive))
    )
    assert.deepEqual(
      symlink.find((e) => e.path === "fx-symlink/passwd")?.type,
      "2"
    )
  })
})
