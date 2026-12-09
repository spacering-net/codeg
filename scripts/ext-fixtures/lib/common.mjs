// Shared helpers of the end-to-end fixture services (README.md in the parent
// directory): arguments, logging, a small HTTP server, reading the examples
// repository through git, and deterministic tar, tar.gz and zip writers.
//
// Node's standard library only (Node 22.2 or later: zlib.crc32). Nothing here
// reaches the network beyond 127.0.0.1.

import { execFileSync } from "node:child_process"
import { createHash } from "node:crypto"
import { realpathSync } from "node:fs"
import { createServer } from "node:http"
import { pathToFileURL } from "node:url"
import { gzipSync, crc32 } from "node:zlib"

export const DEFAULT_EXAMPLES = "/Users/xggz/work/codeg-extensions"
export const DEFAULT_HOST = "127.0.0.1"
const MAX_BUFFER = 512 * 1024 * 1024

// ---------------------------------------------------------------------------
// logging

/** One line on stdout: time, service, message. */
export function log(service, message) {
  process.stdout.write(`${new Date().toISOString()} [${service}] ${message}\n`)
}

/** Whether the module at `moduleUrl` is the script Node was started with. */
export function isMain(moduleUrl) {
  if (!process.argv[1]) return false
  try {
    return moduleUrl === pathToFileURL(realpathSync(process.argv[1])).href
  } catch {
    return false
  }
}

/** Prints the error and exits 1. */
export function fail(service, message) {
  process.stderr.write(
    `${new Date().toISOString()} [${service}] error: ${message}\n`
  )
  process.exit(1)
}

// ---------------------------------------------------------------------------
// git

/** `git -C repo …`: stdout as a Buffer (`encoding: 'buffer'`) or trimmed text. */
export function git(repo, args, { input, encoding = "utf8", env } = {}) {
  const out = execFileSync("git", ["-C", repo, ...args], {
    input,
    env: env ? { ...process.env, ...env } : process.env,
    maxBuffer: MAX_BUFFER,
    stdio: ["pipe", "pipe", "pipe"],
  })
  return encoding === "buffer" ? out : out.toString("utf8").replace(/\n$/, "")
}

/** The commit `ref` names, or null. */
export function commitOf(repo, ref) {
  try {
    return (
      git(repo, ["rev-parse", "--verify", "--quiet", `${ref}^{commit}`]) || null
    )
  } catch {
    return null
  }
}

/** The object's type (`commit`, `tag`, `tree`, `blob`), or null. */
export function typeOf(repo, object) {
  try {
    return git(repo, ["cat-file", "-t", object])
  } catch {
    return null
  }
}

/** Whether `commit` is `tip` or one of its ancestors. */
export function isAncestor(repo, commit, tip) {
  try {
    git(repo, ["merge-base", "--is-ancestor", commit, tip])
    return true
  } catch {
    return false
  }
}

/** The commit time, in seconds since the epoch. */
export function commitTime(repo, commit) {
  return Number(git(repo, ["show", "-s", "--format=%ct", commit]))
}

const CP_BRANCH = /^fixtures\/cp-(\d+(?:\.\d+)*)$/

/** Compares checkpoint numbers segment by segment (`1` < `2.0` < `10`). */
function compareCp(a, b) {
  const x = a.split(".").map(Number)
  const y = b.split(".").map(Number)
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const d = (x[i] ?? -1) - (y[i] ?? -1)
    if (d) return d
  }
  return 0
}

/**
 * The checkpoint's fixture branch (`fixtures/cp-<cp>`), or the highest one
 * when `cp` is not given. Throws when there is none.
 */
export function fixtureBranch(repo, cp) {
  if (cp !== undefined && cp !== null && cp !== "") {
    const branch = `fixtures/cp-${cp}`
    const commit = commitOf(repo, `refs/heads/${branch}`)
    if (!commit) throw new Error(`${repo} has no branch ${branch}`)
    return { cp: String(cp), branch, commit }
  }
  const names = git(repo, [
    "for-each-ref",
    "--format=%(refname:short)",
    "refs/heads/fixtures/",
  ])
    .split("\n")
    .map((name) => CP_BRANCH.exec(name))
    .filter(Boolean)
    .sort((a, b) => compareCp(a[1], b[1]))
  const last = names.at(-1)
  if (!last)
    throw new Error(
      `${repo} has no fixtures/cp-<n> branch (run the checkpoint preparation first)`
    )
  return {
    cp: last[1],
    branch: last[0],
    commit: commitOf(repo, `refs/heads/${last[0]}`),
  }
}

/** The successor commit `fixtures/cp-<cp>-next` (scripts/fixture-refs.mjs of the examples repository), or null. */
export function nextCommit(repo, cp) {
  return commitOf(repo, `refs/heads/fixtures/cp-${cp}-next`)
}

/**
 * Every file under `treeish` (`<commit>:<dir>`), paths relative to it:
 * `{ path, data, executable, symlink }` (a symlink's data is its target).
 */
export function readTree(repo, treeish) {
  const listing = git(repo, ["ls-tree", "-r", "-z", "--full-tree", treeish], {
    encoding: "buffer",
  }).toString("utf8")
  const files = []
  for (const record of listing.split("\0")) {
    if (!record) continue
    const tab = record.indexOf("\t")
    const [mode, type, sha] = record.slice(0, tab).split(" ")
    const path = record.slice(tab + 1)
    if (type !== "blob") continue
    const data = git(repo, ["cat-file", "blob", sha], { encoding: "buffer" })
    files.push({
      path,
      data,
      executable: mode === "100755",
      symlink: mode === "120000",
    })
  }
  return files.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0))
}

/** A JSON file of a commit, or null when it is not there or not JSON. */
export function readJsonAt(repo, commit, path) {
  try {
    return JSON.parse(git(repo, ["show", `${commit}:${path}`]))
  } catch {
    return null
  }
}

/**
 * The examples of a commit: top-level directories with a built package
 * (`<dir>/dist/codeg-extension.json`), with their manifest and
 * `dist/package.json` (D87; null when missing).
 */
export function examplesAt(repo, commit) {
  const dirs = git(repo, ["ls-tree", "-d", "--name-only", commit])
    .split("\n")
    .filter(Boolean)
    .sort()
  const out = []
  for (const dir of dirs) {
    const manifest = readJsonAt(
      repo,
      commit,
      `${dir}/dist/codeg-extension.json`
    )
    if (
      !manifest ||
      typeof manifest.id !== "string" ||
      typeof manifest.version !== "string"
    )
      continue
    out.push({
      dir,
      manifest,
      pkg: readJsonAt(repo, commit, `${dir}/dist/package.json`),
    })
  }
  return out
}

// ---------------------------------------------------------------------------
// hashes

export const sha256Hex = (bytes) =>
  createHash("sha256").update(bytes).digest("hex")
export const sha1Hex = (bytes) => createHash("sha1").update(bytes).digest("hex")
export const sri512 = (bytes) =>
  `sha512-${createHash("sha512").update(bytes).digest("base64")}`

// ---------------------------------------------------------------------------
// archives

const enc = new TextEncoder()

/** Splits a path into ustar's prefix (≤ 155 bytes) and name (≤ 100 bytes). */
function ustarName(path) {
  if (Buffer.byteLength(path) <= 100) return ["", path]
  for (let i = path.length - 1; i > 0; i--) {
    if (path[i] !== "/") continue
    const prefix = path.slice(0, i)
    const name = path.slice(i + 1)
    if (
      Buffer.byteLength(prefix) <= 155 &&
      Buffer.byteLength(name) <= 100 &&
      name
    )
      return [prefix, name]
  }
  throw new Error(`path too long for a tar header: ${path}`)
}

function tarHeader({ path, size, mode, type, linkname = "", mtime }) {
  const h = Buffer.alloc(512)
  const put = (text, at, len) => h.set(enc.encode(text).subarray(0, len), at)
  const octal = (n, len) => `${n.toString(8).padStart(len - 1, "0")}\0`
  const [prefix, name] = ustarName(path)
  put(name, 0, 100)
  put(octal(mode, 8), 100, 8)
  put(octal(0, 8), 108, 8)
  put(octal(0, 8), 116, 8)
  put(octal(size, 12), 124, 12)
  put(octal(mtime, 12), 136, 12)
  put("        ", 148, 8)
  put(type, 156, 1)
  put(linkname, 157, 100)
  put("ustar\0", 257, 6)
  put("00", 263, 2)
  put(prefix, 345, 155)
  let sum = 0
  for (const b of h) sum += b
  put(`${sum.toString(8).padStart(6, "0")}\0 `, 148, 8)
  return h
}

/**
 * A ustar archive of `entries` (`{ path, data, executable }`, or
 * `{ path, symlink: target }`), in the given order, every entry at `mtime`
 * (seconds): the same entries always make the same bytes.
 */
export function tar(entries, mtime = 0) {
  const parts = []
  for (const e of entries) {
    if (e.symlink !== undefined && typeof e.symlink === "string") {
      parts.push(
        tarHeader({
          path: e.path,
          size: 0,
          mode: 0o777,
          type: "2",
          linkname: e.symlink,
          mtime,
        })
      )
      continue
    }
    const data = Buffer.from(e.data)
    parts.push(
      tarHeader({
        path: e.path,
        size: data.length,
        mode: e.executable ? 0o755 : 0o644,
        type: "0",
        mtime,
      })
    )
    parts.push(data)
    const pad = (512 - (data.length % 512)) % 512
    if (pad) parts.push(Buffer.alloc(pad))
  }
  parts.push(Buffer.alloc(1024))
  return Buffer.concat(parts)
}

/** `tar(entries, mtime)`, gzipped (no name or time in the gzip header). */
export const tgz = (entries, mtime = 0) =>
  gzipSync(tar(entries, mtime), { level: 9 })

/** The files of `readTree` as archive entries under `prefix` (`package/`, `<dir>/`, or ''). */
export function entriesOf(files, prefix = "") {
  return files.map((f) =>
    f.symlink
      ? { path: `${prefix}${f.path}`, symlink: f.data.toString("utf8") }
      : { path: `${prefix}${f.path}`, data: f.data, executable: f.executable }
  )
}

/**
 * A zip of regular files, stored (no compression), MS-DOS time 1980-01-01,
 * Unix modes 0644/0755 in the external attributes: deterministic.
 */
export function zip(entries) {
  const locals = []
  const centrals = []
  let offset = 0
  const DOS_TIME = 0
  const DOS_DATE = (0 << 9) | (1 << 5) | 1
  for (const e of entries) {
    const name = Buffer.from(e.path, "utf8")
    const data = Buffer.from(e.data)
    const crc = crc32(data) >>> 0
    const local = Buffer.alloc(30)
    local.writeUInt32LE(0x04034b50, 0)
    local.writeUInt16LE(20, 4)
    local.writeUInt16LE(0x0800, 6)
    local.writeUInt16LE(0, 8)
    local.writeUInt16LE(DOS_TIME, 10)
    local.writeUInt16LE(DOS_DATE, 12)
    local.writeUInt32LE(crc, 14)
    local.writeUInt32LE(data.length, 18)
    local.writeUInt32LE(data.length, 22)
    local.writeUInt16LE(name.length, 26)
    local.writeUInt16LE(0, 28)
    locals.push(local, name, data)
    const central = Buffer.alloc(46)
    central.writeUInt32LE(0x02014b50, 0)
    central.writeUInt16LE((3 << 8) | 20, 4)
    central.writeUInt16LE(20, 6)
    central.writeUInt16LE(0x0800, 8)
    central.writeUInt16LE(0, 10)
    central.writeUInt16LE(DOS_TIME, 12)
    central.writeUInt16LE(DOS_DATE, 14)
    central.writeUInt32LE(crc, 16)
    central.writeUInt32LE(data.length, 20)
    central.writeUInt32LE(data.length, 24)
    central.writeUInt16LE(name.length, 28)
    central.writeUInt16LE(0, 30)
    central.writeUInt16LE(0, 32)
    central.writeUInt16LE(0, 34)
    central.writeUInt16LE(0, 36)
    central.writeUInt32LE(
      ((e.executable ? 0o100755 : 0o100644) << 16) >>> 0,
      38
    )
    central.writeUInt32LE(offset, 42)
    centrals.push(central, name)
    offset += 30 + name.length + data.length
  }
  const centralSize = centrals.reduce((n, b) => n + b.length, 0)
  const end = Buffer.alloc(22)
  end.writeUInt32LE(0x06054b50, 0)
  end.writeUInt16LE(entries.length, 8)
  end.writeUInt16LE(entries.length, 10)
  end.writeUInt32LE(centralSize, 12)
  end.writeUInt32LE(offset, 16)
  return Buffer.concat([...locals, ...centrals, end])
}

// ---------------------------------------------------------------------------
// HTTP

export const json = (status, value, headers = {}) => ({
  status,
  headers: { "content-type": "application/json; charset=utf-8", ...headers },
  body: Buffer.from(JSON.stringify(value, null, 2)),
})
export const bytes = (
  data,
  type = "application/octet-stream",
  headers = {}
) => ({
  status: 200,
  headers: { "content-type": type, ...headers },
  body: Buffer.from(data),
})
export const redirect = (location) => ({
  status: 302,
  headers: { location },
  body: Buffer.alloc(0),
})
export const notFound = (message = "Not Found") => json(404, { message })

/** The request's bearer token (`Bearer x` or GitHub's `token x`), or null. */
export function bearerOf(req) {
  const value = req.headers.authorization
  if (typeof value !== "string") return null
  const match = /^(?:Bearer|token)\s+(.+)$/i.exec(value.trim())
  return match ? match[1] : null
}

/**
 * Serves `handler(req, url)` (→ `{ status, headers, body }`, or a promise of
 * it) on `host:port` (`port` 0: any free port). Logs every request: method,
 * path, status, and whether it carried a token (never the token). Resolves
 * to `{ server, origin }` once listening.
 */
export function serve({ service, host = DEFAULT_HOST, port, handler }) {
  const server = createServer(async (req, res) => {
    let answer
    try {
      const url = new URL(req.url ?? "/", `http://${host}`)
      answer = await handler(req, url)
    } catch (err) {
      answer = json(500, { message: String(err?.message ?? err) })
    }
    const body = answer.body ?? Buffer.alloc(0)
    res.writeHead(answer.status, {
      ...answer.headers,
      "content-length": String(body.length),
    })
    res.end(req.method === "HEAD" ? undefined : body)
    log(
      service,
      `${req.method} ${req.url} → ${answer.status}${req.headers.authorization ? " (token)" : ""}`
    )
  })
  return new Promise((resolve, reject) => {
    server.once("error", reject)
    server.listen(port, host, () => {
      const address = server.address()
      resolve({ server, origin: `http://${host}:${address.port}` })
    })
  })
}

/** Closes the servers on SIGTERM/SIGINT. */
export function closeOnSignal(service, servers) {
  const stop = () => {
    log(service, "stopping")
    for (const s of servers) s.close()
    setTimeout(() => process.exit(0), 500).unref()
  }
  process.on("SIGTERM", stop)
  process.on("SIGINT", stop)
}

/** A port number argument, or the default. */
export function portArg(value, fallback) {
  if (value === undefined) return fallback
  const port = Number(value)
  if (!Number.isInteger(port) || port < 0 || port > 65535)
    throw new Error(`not a port: ${value}`)
  return port
}
