import { defineConfig } from "vitest/config"
import react from "@vitejs/plugin-react"
import path from "node:path"

export default defineConfig({
  plugins: [react()],
  resolve: {
    alias: {
      // The package ships an ESM file but its declared CJS main is absent.
      // Vite needs the concrete module when a real TerminalView is imported.
      "@xterm/addon-ligatures": path.resolve(
        __dirname,
        "./node_modules/@xterm/addon-ligatures/lib/addon-ligatures.mjs"
      ),
      "@": path.resolve(__dirname, "./src"),
      // The same alias esbuild resolves for the bundle: Playwright's sources
      // import each other through it, and honouring it here is what lets them
      // stay byte-identical to upstream.
      "@isomorphic": path.resolve(
        __dirname,
        "./browser-agent/vendor/playwright/isomorphic"
      ),
    },
  },
  test: {
    // Two projects because the two trees need different environments. With
    // `projects`, only the projects run; the root `test` options here are the
    // ones Vitest does not allow per project (coverage).
    projects: [
      {
        // Inherits the plugins and aliases above.
        extends: true,
        test: {
          name: "app",
          environment: "jsdom",
          globals: true,
          setupFiles: ["./src/test-setup.ts"],
          // A limit against tests that hang, not on speed: the heavier ones
          // take half a second alone and passed the default 5 s when the
          // machine was compiling at the same time.
          testTimeout: 15_000,
          // `browser-agent/` is the isolated-world bundle's source. It is
          // outside `src/` because it is built by esbuild, not Next, and its
          // vendored half is held to Playwright's compiler settings rather
          // than ours.
          include: [
            "src/**/*.{test,spec}.{ts,tsx}",
            "browser-agent/**/*.{test,spec}.ts",
          ],
          exclude: ["node_modules", "out", ".next", "src-tauri"],
        },
      },
      {
        // The relay Shell's protocol and service-worker code: plain
        // WebCrypto and streams, no DOM rendering. Node's own globals
        // (`crypto.subtle`, `Uint8Array`, `ReadableStream`) are the ones the
        // code is written against; jsdom swaps some of them for its own
        // realm's copies, which breaks `instanceof` checks between the two.
        // Not extended from the root: the app's setup file needs the DOM.
        test: {
          name: "relay-shell",
          environment: "node",
          globals: true,
          include: ["relay-shell/**/*.{test,spec}.ts"],
          exclude: ["node_modules"],
        },
      },
    ],
    coverage: {
      provider: "v8",
      reporter: ["text", "html"],
      include: ["src/**/*.{ts,tsx}", "relay-shell/src/**/*.ts"],
      exclude: [
        "browser-agent/vendor/**",
        "node_modules/",
        ".next/**",
        "out/**",
        "src/test-setup.ts",
        "**/*.test.{ts,tsx}",
        "**/*.spec.{ts,tsx}",
        "**/*.config.*",
        "**/*.d.ts",
        "src-tauri/**",
      ],
    },
  },
})
