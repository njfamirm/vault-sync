// Bundles the Obsidian plugin (TypeScript + embedded WASM) into plugin/main.js.
import { build } from "esbuild";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const scriptDir = dirname(fileURLToPath(import.meta.url));
const pluginDir = resolve(scriptDir, "..");

await build({
  entryPoints: [resolve(pluginDir, "src/main.ts")],
  outfile: resolve(pluginDir, "main.js"),
  bundle: true,
  format: "cjs",
  platform: "browser",
  target: "es2022",
  external: ["obsidian", "electron", "@codemirror/*", "@lezer/*"],
  minify: false,
  sourcemap: false,
  legalComments: "none",
  logLevel: "info",
  // The wasm-bindgen web glue references import.meta.url only on its unused
  // async fetch path; we always initialize synchronously from embedded bytes.
  logOverride: { "empty-import-meta": "silent" },
});
console.log("built plugin/main.js");
