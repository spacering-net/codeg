// Bundles src/ into dist/ with every dependency inside: Codeg never runs
// `npm install` for an extension, so dist/ must be complete.
import { build } from "esbuild"

await build({
  entryPoints: ["src/index.ts"],
  bundle: true,
  platform: "node",
  format: "esm",
  target: "node20",
  outfile: "dist/index.js",
})
