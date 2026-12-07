// Builds the installable package into dist/. Codeg installs exactly what is
// in dist/ and never runs `npm install` for an extension, so every
// dependency is bundled in.
//
//   codeg-extension.json, README.md,
//   panels/, media/, locales/   -> copied as they are
//   src/index.ts                -> dist/dist/index.js  (runtime.main "dist/index.js")
//   src/mcp/<name>.ts           -> dist/mcp/<name>.js  (an MCP server's args)
//   package.json                -> dist/package.json   (name and version only)
//
// Every path in the manifest is a path inside dist/. The bundles are
// CommonJS, and dist/package.json has no "type": "module".
//
// dist/package.json is there to publish to npm: `npm publish ./dist` makes a
// tarball whose package/ is exactly this package. Its `files` lists every
// entry of dist/, so nothing is left out.
import { build } from "esbuild"
import {
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs"
import { join } from "node:path"

const OUT = "dist"
const STATIC_FILES = ["codeg-extension.json", "README.md"]
const STATIC_DIRS = ["panels", "media", "locales"]

rmSync(OUT, { recursive: true, force: true })
mkdirSync(OUT, { recursive: true })

for (const file of STATIC_FILES) {
  if (existsSync(file)) cpSync(file, join(OUT, file))
}
for (const dir of STATIC_DIRS) {
  if (existsSync(dir)) cpSync(dir, join(OUT, dir), { recursive: true })
}

async function bundle(entry, outfile) {
  await build({
    entryPoints: [entry],
    outfile,
    bundle: true,
    platform: "node",
    format: "cjs",
    target: "node20",
    logLevel: "warning",
  })
}

if (existsSync(join("src", "index.ts"))) {
  await bundle(join("src", "index.ts"), join(OUT, "dist", "index.js"))
}

const mcpSources = join("src", "mcp")
if (existsSync(mcpSources)) {
  for (const name of readdirSync(mcpSources)) {
    if (!name.endsWith(".ts") || name.endsWith(".d.ts")) continue
    await bundle(
      join(mcpSources, name),
      join(OUT, "mcp", name.replace(/\.ts$/, ".js"))
    )
  }
}

const project = JSON.parse(readFileSync("package.json", "utf8"))
const files = readdirSync(OUT)
  .filter((name) => name !== "package.json")
  .sort()
const distPackage = { name: project.name, version: project.version, files }
writeFileSync(
  join(OUT, "package.json"),
  `${JSON.stringify(distPackage, null, 2)}\n`
)

console.log(`build: the package is in ${OUT}/`)
