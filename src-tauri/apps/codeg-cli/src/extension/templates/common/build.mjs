// Builds the installable package into dist/. Codeg installs exactly what is
// in dist/ and never runs `npm install` for an extension, so every
// dependency is bundled in.
//
//   codeg-extension.json, README.md,
//   panels/, media/, locales/   -> copied as they are
//   src/index.ts                -> dist/dist/index.js  (runtime.main "dist/index.js")
//   src/mcp/<name>.ts           -> dist/mcp/<name>.js  (an MCP server's args)
//   src/<entry>.html + .ts/.tsx -> dist/<entry>.html   (each "ui": "frame" panel)
//   package.json                -> dist/package.json   (name and version only)
//
// package.json's "version" must be the manifest's "version": npm publishes
// the one, Codeg installs and shows the other. The build stops when they
// differ; bump both for every release.
//
// Every path in the manifest is a path inside dist/. The Node bundles are
// CommonJS, and dist/package.json has no "type": "module".
//
// An iframe panel ("ui": "frame", "entry": "ui/board.html") is one
// self-contained HTML file: src/ui/board.tsx (or .ts) is bundled for the
// browser (an IIFE, so no top-level await; JSX is React's) and inlined
// before </body> of src/ui/board.html (a bare page with <div id="root"></div>
// when there is none). The CSS it imports (such as
// @spacering-net/codeg-extension/ui/styles.css) becomes one <style> before
// </head>, and the files that CSS refers to are inlined as data: URLs. A
// page without a script is copied as it is.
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
import { dirname, isAbsolute, join, normalize } from "node:path"

const OUT = "dist"

const manifest = JSON.parse(readFileSync("codeg-extension.json", "utf8"))
const project = JSON.parse(readFileSync("package.json", "utf8"))
if (project.version !== manifest.version) {
  throw new Error(
    `build: package.json has version ${project.version} but codeg-extension.json has ${manifest.version}; make them the same (npm publishes the one, Codeg installs the other)`
  )
}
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

// Files the page's CSS refers to (fonts, images) go inline as data: URLs, so
// the page stays one file.
const ASSET_LOADERS = Object.fromEntries(
  [
    ".woff",
    ".woff2",
    ".ttf",
    ".otf",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".webp",
    ".svg",
  ].map((extension) => [extension, "dataurl"])
)

const BARE_PAGE =
  '<!doctype html>\n<html>\n<head><meta charset="utf-8"></head>\n<body>\n<div id="root"></div>\n</body>\n</html>\n'

async function buildFrame(entry) {
  const inside = normalize(entry)
  if (
    isAbsolute(inside) ||
    inside.startsWith("..") ||
    !inside.endsWith(".html")
  ) {
    throw new Error(
      `build: frame entry ${entry} is not an .html path inside the package`
    )
  }
  const page = join("src", inside)
  const script = [".tsx", ".ts"]
    .map((extension) => page.replace(/\.html$/, extension))
    .find((candidate) => existsSync(candidate))
  const target = join(OUT, inside)
  mkdirSync(dirname(target), { recursive: true })
  if (script === undefined) {
    if (!existsSync(page)) {
      throw new Error(
        `build: frame entry ${entry} needs ${page.replace(/\.html$/, ".tsx")}, ${page.replace(/\.html$/, ".ts")} or ${page}`
      )
    }
    cpSync(page, target)
    return
  }
  const result = await build({
    entryPoints: [script],
    // Not written (write: false): names the outputs, so that imported CSS
    // comes out as a second file next to the script.
    outfile: target.replace(/\.html$/, ".js"),
    bundle: true,
    write: false,
    platform: "browser",
    format: "iife",
    target: "es2020",
    jsx: "automatic",
    minify: true,
    loader: ASSET_LOADERS,
    logLevel: "warning",
  })
  const output = (extension) =>
    result.outputFiles.find((file) => file.path.endsWith(extension))?.text
  // A literal "</script" or "</style" would end the inline tag early.
  const code = output(".js").replace(/<\/script/gi, "<\\/script")
  const css = output(".css")?.replace(/<\/style/gi, "<\\/style")
  let html = existsSync(page) ? readFileSync(page, "utf8") : BARE_PAGE
  const style = css ? `<style>${css}</style>` : ""
  // The styles go in <head>; a page without one gets them with the script.
  const styleInHead = style !== "" && html.includes("</head>")
  if (styleInHead) html = html.replace("</head>", () => `${style}\n</head>`)
  const tag = `${styleInHead ? "" : style}<script>${code}</script>`
  const out = html.includes("</body>")
    ? html.replace("</body>", () => `${tag}\n</body>`)
    : `${html}\n${tag}\n`
  writeFileSync(target, out)
}

for (const panel of manifest.contributes?.panels ?? []) {
  if (panel.ui === "frame" && typeof panel.entry === "string") {
    await buildFrame(panel.entry)
  }
}

// Last: dist/package.json lists what is in dist/ now (npm publishes only that).
const files = readdirSync(OUT)
  .filter((name) => name !== "package.json")
  .sort()
const distPackage = { name: project.name, version: project.version, files }
writeFileSync(
  join(OUT, "package.json"),
  `${JSON.stringify(distPackage, null, 2)}\n`
)

console.log(`build: the package is in ${OUT}/`)
